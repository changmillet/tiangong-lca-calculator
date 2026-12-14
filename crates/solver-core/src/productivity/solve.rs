//! Sparse block solves on the original, certified nonnegative supply network.

use super::{BlockStatus, CheckedSolution, Component, DirectionCheck};
use suitesparse_ffi::{CscMatrix, MatrixTriplet, UmfpackFactorization, UmfpackNumericOptions};

const BACKWARD_TOLERANCE: f64 = 1.0e-13;
const NEGATIVE_TOLERANCE: f64 = -1.0e-12;

#[derive(Clone, Copy)]
struct CrossEdge {
    row: usize,
    col: usize,
    value: f64,
}

struct BlockFactor {
    members: Vec<usize>,
    scales: Vec<f64>,
    kernel: BlockKernel,
    outgoing: Vec<CrossEdge>,
    incoming: Vec<CrossEdge>,
}

enum BlockKernel {
    Scalar(f64),
    Coupled(Box<CoupledFactors>),
}

struct CoupledFactors {
    forward: UmfpackFactorization,
    transpose: UmfpackFactorization,
}

impl BlockKernel {
    fn factor(size: usize, entries: &[MatrixTriplet], index: usize) -> Result<Self, String> {
        if size == 1 {
            let diagonal = entries.first().map_or(1.0, |entry| 1.0 + entry.value);
            if !diagonal.is_finite() || diagonal <= 0.0 {
                return Err(format!("block {index} has a nonpositive scalar diagonal"));
            }
            return Ok(Self::Scalar(diagonal));
        }
        let size = i32::try_from(size).map_err(|_| "block dimension exceeds CSC range")?;
        let diagonal = || {
            (0..size).map(|i| MatrixTriplet {
                row: i,
                col: i,
                value: 1.0,
            })
        };
        let matrix = CscMatrix::from_triplet_iter(
            size,
            size,
            entries.iter().copied().chain(diagonal()),
            0.0,
        )
        .map_err(|error| error.to_string())?;
        let transpose = entries
            .iter()
            .map(|entry| MatrixTriplet {
                row: entry.col,
                col: entry.row,
                value: entry.value,
            })
            .chain(diagonal());
        let matrix_t = CscMatrix::from_triplet_iter(size, size, transpose, 0.0)
            .map_err(|error| error.to_string())?;
        let forward = UmfpackFactorization::factorize(matrix, UmfpackNumericOptions::default())
            .map_err(|error| format!("block {index} factorization failed: {error}"))?;
        let transpose = UmfpackFactorization::factorize(matrix_t, UmfpackNumericOptions::default())
            .map_err(|error| format!("transpose block {index} factorization failed: {error}"))?;
        Ok(Self::Coupled(Box::new(CoupledFactors {
            forward,
            transpose,
        })))
    }
}

impl BlockFactor {
    fn solve_coupled(
        &self,
        factors: &CoupledFactors,
        pending: &[Accumulator],
        values: &mut [f64],
        transpose: bool,
    ) -> Result<(), String> {
        // Normalize the complete block RHS by a shared power of two before
        // applying D or D^-1. No intermediate q/s or q*s may overflow, or
        // silently underflow an existing demand to zero.
        let mut parts = Vec::with_capacity(self.members.len());
        let mut shift = i32::MIN;
        for (&member, &scale) in self.members.iter().zip(&self.scales) {
            let rhs = pending[member].value()?;
            let (mantissa, exponent) = scaled_parts(
                rhs,
                if transpose { scale } else { 1.0 },
                if transpose { 1.0 } else { scale },
            );
            if mantissa != 0.0 {
                shift = shift.max(exponent);
            }
            parts.push((mantissa, exponent));
        }
        if shift == i32::MIN {
            return Ok(());
        }
        let rhs: Vec<_> = parts
            .into_iter()
            .map(|(mantissa, exponent)| power_of_two(mantissa, exponent - shift))
            .collect::<Result<_, _>>()?;
        let solved = if transpose {
            factors.transpose.solve(&rhs)
        } else {
            factors.forward.solve(&rhs)
        }
        .map_err(|error| format!("coupled block solve failed: {error}"))?;
        for ((&member, &scale), value) in self.members.iter().zip(&self.scales).zip(solved) {
            values[member] = scaled_value(
                value,
                if transpose { 1.0 } else { scale },
                if transpose { scale } else { 1.0 },
                shift,
            )?;
        }
        Ok(())
    }
}

fn partition(n: usize, blocks: &[Component]) -> Result<(Vec<usize>, Vec<usize>, bool), String> {
    let mut owner = vec![usize::MAX; n];
    let mut local = vec![0; n];
    let mut scaled = false;
    for (index, block) in blocks.iter().enumerate() {
        if block.status != BlockStatus::Productive
            || block.members.is_empty()
            || block.members.len() != block.scales.len()
            || block.members.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err("invalid or uncertified productive block".into());
        }
        for (position, (&member, &scale)) in block.members.iter().zip(&block.scales).enumerate() {
            if member >= n || owner[member] != usize::MAX {
                return Err("block partition is overlapping or out of range".into());
            }
            if !scale.is_finite() || scale <= 0.0 || !scale.recip().is_finite() {
                return Err("invalid Perron scale".into());
            }
            owner[member] = index;
            local[member] = position;
            scaled |= block.members.len() > 1 && scale.to_bits() != 1.0_f64.to_bits();
        }
    }
    if owner.contains(&usize::MAX) {
        return Err("block partition does not cover the operator".into());
    }
    Ok((owner, local, scaled))
}

fn column_positions(t: &CscMatrix, col: usize) -> std::ops::Range<usize> {
    usize::try_from(t.col_ptr[col]).expect("validated CSC offset")
        ..usize::try_from(t.col_ptr[col + 1]).expect("validated CSC offset")
}

pub(super) struct BlockSolver {
    original: CscMatrix,
    blocks: Vec<BlockFactor>,
    scaled: bool,
}

impl BlockSolver {
    pub(super) fn factor(t: &CscMatrix, blocks: &[Component]) -> Result<Self, String> {
        t.validate().map_err(|error| error.to_string())?;
        if t.nrows != t.ncols || t.values.iter().any(|v| !v.is_finite() || *v < 0.0) {
            return Err("block solver requires a finite nonnegative square supply matrix".into());
        }
        let n = t.col_ptr.len() - 1;
        let (owner, local, scaled) = partition(n, blocks)?;
        let mut entries = vec![Vec::new(); blocks.len()];
        let mut outgoing = vec![Vec::new(); blocks.len()];
        let mut incoming = vec![Vec::new(); blocks.len()];
        for col in 0..n {
            for p in column_positions(t, col) {
                let row = usize::try_from(t.row_idx[p]).expect("validated CSC row");
                let value = t.values[p];
                if value == 0.0 {
                    continue;
                }
                if owner[row] < owner[col] {
                    return Err("block order is not consumer-to-provider topological".into());
                }
                if owner[row] == owner[col] {
                    let block = &blocks[owner[col]];
                    let value = scaled_value(
                        -value,
                        block.scales[local[col]],
                        block.scales[local[row]],
                        0,
                    )?;
                    entries[owner[col]].push(MatrixTriplet {
                        row: i32::try_from(local[row]).expect("block fits CSC dimensions"),
                        col: i32::try_from(local[col]).expect("block fits CSC dimensions"),
                        value,
                    });
                } else {
                    let edge = CrossEdge { row, col, value };
                    outgoing[owner[col]].push(edge);
                    incoming[owner[row]].push(edge);
                }
            }
        }
        let mut factors = Vec::with_capacity(blocks.len());
        for (index, block) in blocks.iter().enumerate() {
            let kernel = BlockKernel::factor(block.members.len(), &entries[index], index)?;
            factors.push(BlockFactor {
                members: block.members.clone(),
                scales: block.scales.clone(),
                kernel,
                outgoing: std::mem::take(&mut outgoing[index]),
                incoming: std::mem::take(&mut incoming[index]),
            });
        }
        Ok(Self {
            original: t.clone(),
            blocks: factors,
            scaled,
        })
    }

    pub(super) fn scaling_applied(&self) -> bool {
        self.scaled
    }

    pub(super) fn solve(&self, rhs: &[f64], transpose: bool) -> Result<CheckedSolution, String> {
        if rhs.len() + 1 != self.original.col_ptr.len()
            || rhs.iter().any(|value| !value.is_finite())
        {
            return Err("invalid block solve RHS".into());
        }
        let mut values = self.solve_raw(rhs, transpose)?;
        // IR1 is with the complete original operator, including all cross-block
        // links. An inner UMFPACK refinement cannot substitute for this check.
        let (residual, _) = self.residual(rhs, &values, transpose)?;
        let correction = self.solve_raw(&residual, transpose)?;
        for (value, delta) in values.iter_mut().zip(correction) {
            *value += delta;
            if !value.is_finite() {
                return Err("non-finite global iterative refinement".into());
            }
        }
        let (_, max_backward_error) = self.residual(rhs, &values, transpose)?;
        let min_activity = values.iter().copied().fold(f64::INFINITY, f64::min);
        let require_nonnegative = !transpose || rhs.iter().all(|value| *value >= 0.0);
        if max_backward_error > BACKWARD_TOLERANCE {
            return Err(format!(
                "original-operator backward error {max_backward_error:e} exceeds tolerance"
            ));
        }
        if require_nonnegative && min_activity < NEGATIVE_TOLERANCE {
            return Err(format!(
                "activity {min_activity:e} is below the nonnegative tolerance"
            ));
        }
        Ok(CheckedSolution {
            values,
            check: DirectionCheck {
                max_backward_error,
                min_activity,
                nonfinite_count: 0,
                passed: true,
            },
        })
    }

    fn solve_raw(&self, rhs: &[f64], transpose: bool) -> Result<Vec<f64>, String> {
        let mut pending: Vec<_> = rhs.iter().copied().map(Accumulator::new).collect();
        let mut values = vec![0.0; rhs.len()];
        for step in 0..self.blocks.len() {
            let index = if transpose {
                self.blocks.len() - 1 - step
            } else {
                step
            };
            let block = &self.blocks[index];
            match &block.kernel {
                BlockKernel::Scalar(diagonal) => {
                    let member = block.members[0];
                    let rhs = pending[member].value()?;
                    let result = rhs / diagonal;
                    if !result.is_finite() || (rhs != 0.0 && result == 0.0) {
                        return Err("scalar solve overflows or loses a nonzero value".into());
                    }
                    values[member] = result;
                }
                BlockKernel::Coupled(factors) => {
                    block.solve_coupled(factors, &pending, &mut values, transpose)?;
                }
            }
            for edge in if transpose {
                &block.incoming
            } else {
                &block.outgoing
            } {
                let (target, source) = if transpose {
                    (edge.col, edge.row)
                } else {
                    (edge.row, edge.col)
                };
                pending[target].add_product(edge.value, values[source])?;
            }
        }
        Ok(values)
    }

    fn residual(
        &self,
        rhs: &[f64],
        values: &[f64],
        transpose: bool,
    ) -> Result<(Vec<f64>, f64), String> {
        let t = &self.original;
        let mut sums: Vec<_> = rhs.iter().copied().map(Accumulator::new).collect();
        let mut denominators = vec![Magnitude::default(); rhs.len()];
        for (&value, denominator) in rhs.iter().zip(&mut denominators) {
            denominator.add(value.abs());
        }
        for col in 0..rhs.len() {
            let mut diagonal = 1.0;
            for p in column_positions(t, col) {
                let row = usize::try_from(t.row_idx[p]).expect("validated CSC row");
                if row == col {
                    diagonal -= t.values[p];
                    continue;
                }
                let (target, source) = if transpose { (col, row) } else { (row, col) };
                let product = sums[target].add_product(t.values[p], values[source])?;
                denominators[target].add(product.abs());
            }
            let product = sums[col].add_product(-diagonal, values[col])?;
            denominators[col].add(product.abs());
        }
        let mut residual = Vec::with_capacity(rhs.len());
        let mut maximum = 0.0_f64;
        for (sum, denominator) in sums.into_iter().zip(denominators) {
            let value = sum.value()?;
            let error = denominator.ratio(value.abs());
            if !error.is_finite() {
                return Err("non-finite original-operator backward error".into());
            }
            maximum = maximum.max(error);
            residual.push(value);
        }
        Ok((residual, maximum))
    }
}

/// Binary decomposition keeps both subnormal source entries and scales > 1.
fn binary_parts(value: f64) -> (f64, i32) {
    if value == 0.0 {
        return (value, 0);
    }
    let bits = value.to_bits();
    let exponent = i32::try_from((bits >> 52) & 0x7ff).expect("eleven-bit exponent");
    if exponent == 0 {
        let (mantissa, exponent) = binary_parts(value * 18_014_398_509_481_984.0);
        return (mantissa, exponent - 54);
    }
    (
        f64::from_bits((bits & 0x800f_ffff_ffff_ffff) | (1023_u64 << 52)),
        exponent - 1023,
    )
}

fn scaled_parts(value: f64, numerator: f64, denominator: f64) -> (f64, i32) {
    let (v, ve) = binary_parts(value);
    if numerator.to_bits() == denominator.to_bits() {
        return (v, ve);
    }
    let (a, ae) = binary_parts(numerator);
    let (b, be) = binary_parts(denominator);
    (v * a / b, ve + ae - be)
}

fn scaled_value(value: f64, numerator: f64, denominator: f64, shift: i32) -> Result<f64, String> {
    if !value.is_finite() {
        return Err("non-finite scaled solve value".into());
    }
    let (mantissa, exponent) = scaled_parts(value, numerator, denominator);
    power_of_two(mantissa, exponent + shift)
}

fn power_of_two(mut value: f64, mut exponent: i32) -> Result<f64, String> {
    let nonzero = value != 0.0;
    while exponent > 512 {
        value *= f64::from_bits(1535_u64 << 52);
        exponent -= 512;
    }
    while exponent < -512 {
        value *= f64::from_bits(511_u64 << 52);
        exponent += 512;
    }
    value *= f64::from_bits((u64::try_from(exponent + 1023).expect("bounded exponent")) << 52);
    if !value.is_finite() || (nonzero && value == 0.0) {
        return Err("scaling overflows or loses a nonzero value".into());
    }
    Ok(value)
}

/// Diagnostic product for the inventory, indicator score and adjoint RHS.
/// Apply the same nonzero and finite-term checks as the original operator
/// residual. A later scaling cannot recover a term already rounded to zero.
pub fn checked_product(
    matrix: &CscMatrix,
    input: &[f64],
    transpose: bool,
) -> Result<Vec<f64>, String> {
    matrix.validate().map_err(|e| e.to_string())?;
    let rows = usize::try_from(matrix.nrows).expect("validated rows");
    let cols = matrix.col_ptr.len() - 1;
    let (size, required) = if transpose {
        (cols, rows)
    } else {
        (rows, cols)
    };
    if input.len() != required || input.iter().any(|x| !x.is_finite()) {
        return Err("invalid diagnostic vector".into());
    }
    let mut result = vec![Accumulator::new(0.0); size];
    for col in 0..cols {
        for k in column_positions(matrix, col) {
            let row = usize::try_from(matrix.row_idx[k]).expect("validated row");
            let (target, source) = if transpose { (col, row) } else { (row, col) };
            result[target].add_product(matrix.values[k], input[source])?;
        }
    }
    result.into_iter().map(Accumulator::value).collect()
}

#[derive(Clone, Copy)]
struct Accumulator {
    sum: f64,
    error: f64,
}

impl Accumulator {
    fn new(sum: f64) -> Self {
        Self { sum, error: 0.0 }
    }

    fn add(&mut self, value: f64) -> Result<(), String> {
        let next = self.sum + value;
        let lost = if self.sum.abs() >= value.abs() {
            (self.sum - next) + value
        } else {
            (value - next) + self.sum
        };
        self.error += lost;
        self.sum = next;
        if !self.sum.is_finite() || !self.error.is_finite() {
            return Err("non-finite sparse accumulation".into());
        }
        Ok(())
    }

    fn add_product(&mut self, coefficient: f64, value: f64) -> Result<f64, String> {
        let product = coefficient * value;
        if !product.is_finite() || (coefficient != 0.0 && value != 0.0 && product == 0.0) {
            return Err("sparse product overflows or loses a nonzero value".into());
        }
        self.add(product)?;
        self.add(coefficient.mul_add(value, -product))?;
        Ok(product)
    }

    fn value(self) -> Result<f64, String> {
        let value = self.sum + self.error;
        if value.is_finite() {
            Ok(value)
        } else {
            Err("non-finite compensated sum".into())
        }
    }
}

/// Accumulate |b| + |I-T| |x| without overflowing the denominator and then
/// accepting an artificial zero relative error from division by infinity.
#[derive(Clone, Copy, Default)]
struct Magnitude {
    scale: f64,
    total: f64,
}

impl Magnitude {
    fn add(&mut self, value: f64) {
        if value > self.scale {
            self.total = self.total * (self.scale / value) + 1.0;
            self.scale = value;
        } else if value != 0.0 {
            self.total += value / self.scale;
        }
    }

    fn ratio(self, numerator: f64) -> f64 {
        if self.scale == 0.0 {
            if numerator == 0.0 { 0.0 } else { f64::INFINITY }
        } else {
            (numerator / self.scale) / self.total
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matrix(n: i32, entries: &[(i32, i32, f64)]) -> CscMatrix {
        CscMatrix::from_triplet_iter(
            n,
            n,
            entries
                .iter()
                .map(|&(row, col, value)| MatrixTriplet { row, col, value }),
            0.0,
        )
        .unwrap()
    }

    fn component(members: &[usize], scales: &[f64]) -> Component {
        Component {
            members: members.to_vec(),
            status: BlockStatus::Productive,
            lower: Some(0.0),
            upper: Some(0.5),
            radius: Some(0.25),
            iterations: 1,
            scales: scales.to_vec(),
        }
    }

    fn close(actual: f64, expected: f64) {
        assert!(actual.is_finite());
        assert!(
            (actual - expected).abs() <= expected.abs() * 2e-13,
            "{actual:e} != {expected:e}"
        );
    }

    #[test]
    fn extreme_dag_preserves_micro_links_in_both_directions_and_original() {
        let t = matrix(5, &[(1, 0, 1e9), (2, 1, 1e-22), (3, 2, 1e9), (4, 3, 1e-22)]);
        let original = t.clone();
        let blocks: Vec<_> = (0..5).map(|i| component(&[i], &[1.0])).collect();
        let solver = BlockSolver::factor(&t, &blocks).unwrap();
        assert!(!solver.scaling_applied());
        for (rhs, transpose, expected) in [
            (
                [1.0, 0.0, 0.0, 0.0, 0.0],
                false,
                [1.0, 1e9, 1e-13, 1e-4, 1e-26],
            ),
            (
                [0.0, 0.0, 0.0, 0.0, 1.0],
                true,
                [1e-26, 1e-35, 1e-13, 1e-22, 1.0],
            ),
        ] {
            let result = solver.solve(&rhs, transpose).unwrap();
            assert!(result.check.passed && result.check.max_backward_error <= 1e-13);
            for (&value, expected) in result.values.iter().zip(expected) {
                close(value, expected);
            }
        }
        assert_eq!(t, original);
        assert_eq!(solver.original, original);
    }

    #[test]
    fn large_dag_uses_only_scalar_kernels_and_keeps_small_supplies() {
        let n = 20_000_i32;
        let entries: Vec<_> = (1..n)
            .map(|i| (i, 0, if i % 2 == 0 { 1e-22 } else { 1e9 }))
            .collect();
        let t = matrix(n, &entries);
        let blocks: Vec<_> = (0..usize::try_from(n).unwrap())
            .map(|i| component(&[i], &[1.0]))
            .collect();
        let solver = BlockSolver::factor(&t, &blocks).unwrap();
        assert!(
            solver
                .blocks
                .iter()
                .all(|b| matches!(b.kernel, BlockKernel::Scalar(_)))
        );
        assert!(std::mem::size_of::<BlockFactor>() <= 128);
        let mut rhs = vec![0.0; blocks.len()];
        rhs[0] = 1.0;
        let result = solver.solve(&rhs, false).unwrap();
        for (i, &value) in result.values.iter().enumerate().skip(1) {
            close(value, if i % 2 == 0 { 1e-22 } else { 1e9 });
        }
        rhs.fill(1.0);
        let transpose = solver.solve(&rhs, true).unwrap();
        close(transpose.values[0], 1.0 + 10_000.0 * 1e9);
        assert!(
            transpose.values[1..]
                .iter()
                .all(|x| x.to_bits() == 1.0_f64.to_bits())
        );
        assert!(result.check.passed && transpose.check.passed);
        assert_eq!(solver.original, t);
    }

    #[test]
    fn scaled_cycle_with_overflowing_scale_ratio_and_subnormal_edge() {
        let t = matrix(2, &[(0, 1, 1e308), (1, 0, 1e-320)]);
        let solver = BlockSolver::factor(&t, &[component(&[0, 1], &[1e157, 1e-157])]).unwrap();
        assert!(solver.scaling_applied());
        let denominator = 1.0 - 1e308 * 1e-320;
        let result = solver.solve(&[0.0, 1e-200], false).unwrap();
        close(result.values[0], 1e108 / denominator);
        close(result.values[1], 1e-200 / denominator);
        let transpose = solver.solve(&[1e-200, 0.0], true).unwrap();
        close(transpose.values[0], 1e-200 / denominator);
        close(transpose.values[1], 1e108 / denominator);
    }

    #[test]
    fn scalar_block_ignores_vacuous_scaling_without_underflow() {
        let t = matrix(1, &[(0, 0, 0.25)]);
        let solver = BlockSolver::factor(&t, &[component(&[0], &[1e300])]).unwrap();
        for transpose in [false, true] {
            let result = solver.solve(&[1e-300], transpose).unwrap();
            close(result.values[0], 1e-300 / 0.75);
        }
    }

    #[test]
    fn coupled_rhs_is_scaled_before_an_unrepresentable_intermediate_division() {
        let t = matrix(2, &[(0, 1, 0.2), (1, 0, 0.3)]);
        let solver = BlockSolver::factor(
            &t,
            &[component(
                &[0, 1],
                &[0.2_f64.sqrt() * 1e300, 0.3_f64.sqrt() * 1e300],
            )],
        )
        .unwrap();
        for transpose in [false, true] {
            let result = solver.solve(&[1e-300, 0.0], transpose).unwrap();
            close(result.values[0], 1e-300 / 0.94);
            close(
                result.values[1],
                (if transpose { 0.2 } else { 0.3 }) * 1e-300 / 0.94,
            );
            assert!(result.check.passed);
        }
    }

    #[test]
    fn multiple_blocks_with_a_cycle_and_signed_adjoint() {
        let t = matrix(4, &[(1, 0, 2.0), (2, 1, 0.2), (1, 2, 0.3), (3, 2, 4.0)]);
        let blocks = [
            component(&[0], &[1.0]),
            component(&[1, 2], &[1.2, 0.9]),
            component(&[3], &[1.0]),
        ];
        let solver = BlockSolver::factor(&t, &blocks).unwrap();
        let forward = solver.solve(&[1.0, 0.0, 0.0, 0.0], false).unwrap();
        close(forward.values[1], 2.0 / 0.94);
        close(forward.values[2], 0.4 / 0.94);
        close(forward.values[3], 1.6 / 0.94);
        let signed = solver.solve(&[-1.0, 2.0, -3.0, -4.0], true).unwrap();
        assert!(signed.check.passed && signed.values.iter().any(|x| *x < 0.0));
        assert!(solver.solve(&[-1.0, 0.0, 0.0, 0.0], false).is_err());
    }

    #[test]
    fn singular_and_nonfinite_factors_and_invalid_partitions_fail() {
        let singular = matrix(1, &[(0, 0, 1.0)]);
        assert!(BlockSolver::factor(&singular, &[component(&[0], &[1.0])]).is_err());
        let singular_cycle = matrix(2, &[(0, 1, 1.0), (1, 0, 1.0)]);
        assert!(BlockSolver::factor(&singular_cycle, &[component(&[0, 1], &[1.0, 1.0])]).is_err());
        let signed = matrix(1, &[(0, 0, -0.25)]);
        assert!(BlockSolver::factor(&signed, &[component(&[0], &[1.0])]).is_err());
        let mut t = matrix(2, &[(1, 0, 1.0)]);
        assert!(
            BlockSolver::factor(&t, &[component(&[1], &[1.0]), component(&[0], &[1.0])]).is_err()
        );
        assert!(BlockSolver::factor(&t, &[component(&[0], &[1.0])]).is_err());
        assert!(BlockSolver::factor(&t, &[component(&[0, 0], &[1.0, 1.0])]).is_err());
        for scale in [0.0, -1.0, f64::INFINITY, f64::NAN, 1e-320] {
            assert!(BlockSolver::factor(&t, &[component(&[0, 1], &[scale, 1.0])]).is_err());
        }
        t.values[0] = f64::NAN;
        assert!(BlockSolver::factor(&t, &[component(&[0, 1], &[1.0, 1.0])]).is_err());
    }

    #[test]
    fn nonfinite_rhs_overflow_and_nonproductive_solutions_never_succeed() {
        let t = matrix(1, &[(0, 0, 1.25)]);
        assert!(BlockSolver::factor(&t, &[component(&[0], &[1.0])]).is_err());
        let identity = matrix(1, &[]);
        let solver = BlockSolver::factor(&identity, &[component(&[0], &[1.0])]).unwrap();
        assert!(solver.solve(&[f64::NAN], true).is_err());
        assert!(solver.solve(&[], false).is_err());
        let t = matrix(2, &[(1, 0, 1e308)]);
        let solver =
            BlockSolver::factor(&t, &[component(&[0], &[1.0]), component(&[1], &[1.0])]).unwrap();
        assert!(solver.solve(&[2.0, 0.0], false).is_err());
    }

    #[test]
    fn denominator_overflow_cannot_manufacture_zero_backward_error() {
        let mut denominator = Magnitude::default();
        denominator.add(1e308);
        denominator.add(1e308);
        close(denominator.ratio(1e295), 5e-14);
        assert!(denominator.ratio(1e296) > BACKWARD_TOLERANCE);
        let identity = matrix(1, &[]);
        let solver = BlockSolver::factor(&identity, &[component(&[0], &[1.0])]).unwrap();
        let result = solver.solve(&[-1e-13], false).unwrap();
        assert_eq!(result.values, vec![-1e-13]); // retained, never clipped to zero
    }
}
