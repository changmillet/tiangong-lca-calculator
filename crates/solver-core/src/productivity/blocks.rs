//! Sparse, iterative SCC decomposition and nonnegative block certificates.

use super::{BlockStatus, Component};
use suitesparse_ffi::CscMatrix;

const MAX_ITERATIONS: usize = 512;
const RELATIVE_GAP: f64 = 1.0e-12;
const FRACTION: u64 = (1_u64 << 52) - 1;

fn index(value: i32) -> usize {
    usize::try_from(value).expect("nonnegative index in validated CSC")
}

#[derive(Clone, Copy)]
struct Edge {
    row: usize,
    col: usize,
    value: f64,
}

/// Input shape, indices, finiteness and absence of explicit zeroes are checked
/// by the caller. Graph edges go from the consumer column to the provider row.
pub(super) fn analyze(t: &CscMatrix) -> Vec<Component> {
    let n = index(t.ncols);
    if n == 0 {
        return Vec::new();
    }
    // The transpose is only an adjacency list, not a dense numerical matrix.
    let mut offsets = vec![0_usize; n + 1];
    for &row in &t.row_idx {
        offsets[index(row) + 1] += 1;
    }
    for i in 0..n {
        offsets[i + 1] += offsets[i];
    }
    let mut incoming = vec![0_usize; t.values.len()];
    let mut cursor = offsets[..n].to_vec();
    for col in 0..n {
        for &row in &t.row_idx[index(t.col_ptr[col])..index(t.col_ptr[col + 1])] {
            let row = index(row);
            incoming[cursor[row]] = col;
            cursor[row] += 1;
        }
    }
    let mut visited = vec![false; n];
    let mut finish = Vec::with_capacity(n);
    let mut stack = Vec::new();
    for root in 0..n {
        if visited[root] {
            continue;
        }
        visited[root] = true;
        stack.push((root, index(t.col_ptr[root])));
        while let Some((node, next)) = stack.last_mut() {
            if *next == index(t.col_ptr[*node + 1]) {
                finish.push(*node);
                stack.pop();
                continue;
            }
            let child = index(t.row_idx[*next]);
            *next += 1;
            if !visited[child] {
                visited[child] = true;
                stack.push((child, index(t.col_ptr[child])));
            }
        }
    }
    // Kosaraju's reverse-finish traversal yields a topological order of the
    // original consumer -> provider condensation graph, not the reverse order.
    let mut owner = vec![usize::MAX; n];
    let mut members = Vec::new();
    let mut todo = Vec::new();
    for &root in finish.iter().rev() {
        if owner[root] != usize::MAX {
            continue;
        }
        let id = members.len();
        let mut block = Vec::new();
        owner[root] = id;
        todo.push(root);
        while let Some(node) = todo.pop() {
            block.push(node);
            for &child in &incoming[offsets[node]..offsets[node + 1]] {
                if owner[child] == usize::MAX {
                    owner[child] = id;
                    todo.push(child);
                }
            }
        }
        block.sort_unstable();
        members.push(block);
    }
    let mut local = vec![0; n];
    for block in &members {
        for (i, &node) in block.iter().enumerate() {
            local[node] = i;
        }
    }
    let mut edges = vec![Vec::new(); members.len()];
    for col in 0..n {
        for p in index(t.col_ptr[col])..index(t.col_ptr[col + 1]) {
            let row = index(t.row_idx[p]);
            if owner[row] == owner[col] {
                edges[owner[col]].push(Edge {
                    row: local[row],
                    col: local[col],
                    value: t.values[p],
                });
            }
        }
    }
    members
        .into_iter()
        .zip(edges)
        .map(|(nodes, edges)| component(nodes, &edges))
        .collect()
}

fn result(
    members: Vec<usize>,
    bounds: Option<(f64, f64)>,
    iterations: usize,
    scales: Vec<f64>,
    converged: bool,
) -> Component {
    let (lower, upper) = bounds.map_or((None, None), |(lo, hi)| {
        (lo.is_finite().then_some(lo), hi.is_finite().then_some(hi))
    });
    let radius = lower.zip(upper).map(|(lo, hi)| lo + (hi - lo) * 0.5);
    let status = if !converged {
        BlockStatus::Unresolved
    } else if lower.is_some_and(|lo| lo >= 1.0) {
        BlockStatus::Nonproductive
    } else if upper.is_some_and(|hi| hi < 1.0) {
        BlockStatus::Productive
    } else {
        BlockStatus::Unresolved
    };
    Component {
        members,
        status,
        lower,
        upper,
        radius,
        iterations,
        scales: if status == BlockStatus::Unresolved {
            Vec::new()
        } else {
            scales
        },
    }
}

fn component(members: Vec<usize>, edges: &[Edge]) -> Component {
    if edges.iter().any(|edge| edge.value < 0.0) {
        return Component {
            members,
            status: BlockStatus::Signed,
            lower: None,
            upper: None,
            radius: None,
            iterations: 0,
            scales: Vec::new(),
        };
    }
    if members.len() == 1 {
        let diagonal = edges.first().map_or(0.0, |edge| edge.value);
        return result(members, Some((diagonal, diagonal)), 0, vec![1.0], true);
    }
    if members.len() == 2 && edges.len() == 2 && edges.iter().all(|e| e.row != e.col) {
        let a = edges.iter().find(|e| e.row == 0).unwrap().value;
        let b = edges.iter().find(|e| e.row == 1).unwrap().value;
        let (lo, hi) = two_cycle_bounds(a, b);
        // sqrt(a), sqrt(b) is a positive RIGHT eigenvector. Center it with
        // one exact binary power; two tiny equal square roots otherwise
        // needlessly underflow T*x before the caller's division.
        let sa = a.sqrt();
        let sb = b.sqrt();
        let shift = -(parts(sa).1 + parts(sb).1).div_euclid(2);
        return result(
            members,
            Some((lo, hi)),
            0,
            vec![scale(sa, shift).0, scale(sb, shift).0],
            true,
        );
    }
    perron(members, edges)
}

// Exact binary decomposition, including subnormal values.
fn parts(value: f64) -> (f64, i32) {
    let (value, adjustment) = if value.to_bits() >> 52 == 0 {
        (value * 4_503_599_627_370_496.0, -52)
    } else {
        (value, 0)
    };
    let bits = value.to_bits();
    let exponent = i32::try_from((bits >> 52) & 0x7ff).expect("11-bit exponent");
    (
        f64::from_bits((1023_u64 << 52) | (bits & FRACTION)),
        exponent - 1023 + adjustment,
    )
}

// Endpoints of an exact positive operation. FMA recovers its rounding-error
// sign; bounded mantissas ensure that this residual cannot itself underflow.
fn multiply(a: f64, b: f64) -> (f64, f64) {
    let p = a * b;
    let error = a.mul_add(b, -p);
    (
        if error < 0.0 { p.next_down() } else { p },
        if error > 0.0 { p.next_up() } else { p },
    )
}

fn divide(a: f64, b: f64) -> (f64, f64) {
    let q = a / b;
    let remainder = (-q).mul_add(b, a);
    (
        if remainder < 0.0 { q.next_down() } else { q },
        if remainder > 0.0 { q.next_up() } else { q },
    )
}

fn scale(value: f64, exponent: i32) -> (f64, f64) {
    let (mantissa, base) = parts(value);
    let exponent = base + exponent;
    if exponent > 1023 {
        return (f64::MAX, f64::INFINITY);
    }
    if exponent < -1074 {
        return (0.0, f64::from_bits(1));
    }
    if exponent >= -1022 {
        let exact = f64::from_bits(
            (u64::try_from(exponent + 1023).expect("normal exponent") << 52)
                | (mantissa.to_bits() & FRACTION),
        );
        return (exact, exact);
    }
    let shift = u32::try_from(-1022 - exponent).expect("positive subnormal shift");
    let significand = (1_u64 << 52) | (mantissa.to_bits() & FRACTION);
    let floor = significand >> shift;
    let remainder = significand & ((1_u64 << shift) - 1);
    (
        f64::from_bits(floor),
        f64::from_bits(floor + u64::from(remainder != 0)),
    )
}

fn term(a: f64, x: f64, y: f64) -> (f64, f64) {
    let (a, ae) = parts(a);
    let (x, xe) = parts(x);
    let (y, ye) = parts(y);
    let (lo, hi) = multiply(a, x);
    let lo = divide(lo, y).0;
    let hi = divide(hi, y).1;
    (scale(lo, ae + xe - ye).0, scale(hi, ae + xe - ye).1)
}

fn add(a: f64, b: f64) -> (f64, f64) {
    let sum = a + b;
    if !sum.is_finite() {
        return (f64::MAX, f64::INFINITY);
    }
    let tail = sum - a;
    let error = (a - (sum - tail)) + (b - tail);
    (
        if error < 0.0 { sum.next_down() } else { sum },
        if error > 0.0 { sum.next_up() } else { sum },
    )
}

fn sqrt_bounds(value: f64) -> (f64, f64) {
    let root = value.sqrt();
    let error = root.mul_add(root, -value);
    (
        if error > 0.0 { root.next_down() } else { root },
        if error < 0.0 { root.next_up() } else { root },
    )
}

fn two_cycle_bounds(a: f64, b: f64) -> (f64, f64) {
    if a.to_bits() == b.to_bits() {
        return (a, a);
    }
    let (am, ae) = parts(a);
    let (bm, be) = parts(b);
    let exponent = ae + be;
    let (mut lo, mut hi) = multiply(am, bm);
    if exponent.rem_euclid(2) != 0 {
        lo *= 2.0;
        hi *= 2.0;
    }
    let half = exponent.div_euclid(2);
    let mut lower = scale(sqrt_bounds(lo).0, half).0.max(a.min(b));
    let upper = scale(sqrt_bounds(hi).1, half).1.min(a.max(b));
    // Certify rho>=1 without rounding sqrt across the threshold.
    let product = am * bm;
    let remainder = am.mul_add(bm, -product);
    if exponent >= 0
        || (exponent == -1
            && (product > 2.0 || (product.to_bits() == 2.0_f64.to_bits() && remainder >= 0.0)))
    {
        lower = lower.max(1.0);
    }
    (lower, upper)
}

fn collatz(edges: &[Edge], values: &[f64], low: &mut [f64], high: &mut [f64]) -> (f64, f64) {
    low.fill(0.0);
    high.fill(0.0);
    for edge in edges {
        let (lo, hi) = term(edge.value, values[edge.col], values[edge.row]);
        low[edge.row] = add(low[edge.row], lo).0;
        high[edge.row] = add(high[edge.row], hi).1;
    }
    (
        low.iter().copied().fold(f64::INFINITY, f64::min),
        high.iter().copied().fold(0.0, f64::max),
    )
}

fn perron(members: Vec<usize>, edges: &[Edge]) -> Component {
    let n = members.len();
    let mut logs = vec![0.0_f64; n];
    let mut values = vec![1.0; n];
    let mut low = vec![0.0; n];
    let mut high = vec![0.0; n];
    let mut maxima = vec![f64::NEG_INFINITY; n];
    let mut sums = vec![0.0; n];
    let mut bounds = (0.0_f64, f64::INFINITY);
    for iteration in 1..=MAX_ITERATIONS {
        let current = collatz(edges, &values, &mut low, &mut high);
        bounds.0 = bounds.0.max(current.0);
        bounds.1 = bounds.1.min(current.1);
        if current.1.is_finite() && current.0 / current.1 >= 1.0 - RELATIVE_GAP {
            return result(members, Some(bounds), iteration, values, true);
        }
        // Geometric damping, x_next=sqrt(x*(T*x)), removes a pure power
        // iteration's periodic sign/phase oscillation. Logs are used only to
        // choose the next positive vector; the certificate above uses outward
        // binary arithmetic on every original nonzero, never log estimates.
        maxima.fill(f64::NEG_INFINITY);
        for edge in edges {
            maxima[edge.row] = maxima[edge.row].max(edge.value.ln() + logs[edge.col]);
        }
        sums.fill(0.0);
        for edge in edges {
            sums[edge.row] += (edge.value.ln() + logs[edge.col] - maxima[edge.row]).exp();
        }
        for i in 0..n {
            logs[i] = 0.5 * (logs[i] + maxima[i] + sums[i].ln());
        }
        let min = logs.iter().copied().fold(f64::INFINITY, f64::min);
        let max = logs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let center = min + (max - min) * 0.5;
        for i in 0..n {
            logs[i] -= center;
            values[i] = logs[i].exp();
            if !values[i].is_finite() || values[i] <= 0.0 || !values[i].recip().is_finite() {
                return result(members, Some(bounds), iteration, Vec::new(), false);
            }
        }
    }
    result(members, Some(bounds), MAX_ITERATIONS, Vec::new(), false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use suitesparse_ffi::MatrixTriplet;

    fn matrix(n: i32, entries: &[(i32, i32, f64)]) -> CscMatrix {
        let entries: Vec<_> = entries
            .iter()
            .map(|&(row, col, value)| MatrixTriplet { row, col, value })
            .collect();
        CscMatrix::from_triplets(n, n, &entries, 0.0).unwrap()
    }

    fn check_order(t: &CscMatrix, blocks: &[Component]) {
        let mut owner = vec![usize::MAX; index(t.ncols)];
        for (b, block) in blocks.iter().enumerate() {
            assert!(block.members.windows(2).all(|p| p[0] < p[1]));
            for &i in &block.members {
                assert_eq!(owner[i], usize::MAX);
                owner[i] = b;
            }
        }
        for col in 0..index(t.ncols) {
            for &row in &t.row_idx[index(t.col_ptr[col])..index(t.col_ptr[col + 1])] {
                let row = index(row);
                if owner[row] != owner[col] {
                    assert!(owner[col] < owner[row]);
                }
            }
        }
        assert!(owner.iter().all(|&x| x != usize::MAX));
    }

    #[test]
    fn consumer_before_provider_and_sorted_members() {
        let t = matrix(
            6,
            &[
                (0, 2, 2.0),
                (2, 3, 0.2),
                (3, 2, 0.3),
                (4, 0, 1e-22),
                (5, 4, 1e9),
            ],
        );
        let blocks = analyze(&t);
        check_order(&t, &blocks);
        assert!(blocks.iter().any(|b| b.members == vec![2, 3]));
    }

    #[test]
    fn deep_dag_is_iterative_and_has_zero_block_radii() {
        let n = 30_000;
        let edges: Vec<_> = (0..n - 1)
            .map(|i| (i + 1, i, if i % 2 == 0 { 1e-22 } else { 1e9 }))
            .collect();
        let t = matrix(n, &edges);
        let blocks = analyze(&t);
        check_order(&t, &blocks);
        assert_eq!(blocks.len(), index(n));
        assert!(
            blocks
                .iter()
                .all(|b| b.radius == Some(0.0) && b.status == BlockStatus::Productive)
        );
    }

    #[test]
    fn singleton_is_exact_including_self_loop_and_signed() {
        for x in [0.75, 1.0, 1.25, f64::from_bits(1), f64::MAX] {
            let b = analyze(&matrix(1, &[(0, 0, x)])).remove(0);
            assert_eq!((b.lower, b.upper, b.radius), (Some(x), Some(x), Some(x)));
            assert_eq!(b.scales, vec![1.0]);
            assert_eq!(
                b.status,
                if x < 1.0 {
                    BlockStatus::Productive
                } else {
                    BlockStatus::Nonproductive
                }
            );
        }
        let b = analyze(&matrix(1, &[(0, 0, -0.5)])).remove(0);
        assert_eq!(b.status, BlockStatus::Signed);
        assert!(b.radius.is_none());
    }

    #[test]
    fn periodic_two_cycle_catches_off_diagonal_nonproductivity() {
        let b = analyze(&matrix(2, &[(0, 1, 1.0), (1, 0, 1.25)])).remove(0);
        let rho = 1.25_f64.sqrt();
        assert!(b.lower.unwrap() <= rho && b.upper.unwrap() >= rho);
        assert_eq!(b.status, BlockStatus::Nonproductive);
        let critical = analyze(&matrix(2, &[(0, 1, 1.0), (1, 0, 1.0)])).remove(0);
        assert_eq!((critical.lower, critical.upper), (Some(1.0), Some(1.0)));
        assert_eq!(critical.status, BlockStatus::Nonproductive);
    }

    #[test]
    fn periodic_right_vector_and_extreme_products() {
        for (a, b, rho) in [
            (2.0, 0.125, 0.5),
            (1e300, 1e-302, 0.1),
            (1e-300, 1e-300, 1e-300),
            (f64::MAX, f64::from_bits(1), 2.980_232_238_769_531e-8),
        ] {
            let block = analyze(&matrix(2, &[(0, 1, a), (1, 0, b)])).remove(0);
            assert_eq!(block.status, BlockStatus::Productive);
            assert!((block.radius.unwrap() / rho - 1.0).abs() < 1e-12);
            assert!(
                block
                    .scales
                    .iter()
                    .all(|x| *x > 0.0 && x.is_finite() && x.recip().is_finite())
            );
            let r0 = a * block.scales[1] / block.scales[0];
            let r1 = b * block.scales[0] / block.scales[1];
            assert!((r0 / rho - 1.0).abs() < 1e-12 && (r1 / rho - 1.0).abs() < 1e-12);
        }
    }

    #[test]
    fn damped_iteration_handles_three_cycle_extreme_ratios() {
        let b = analyze(&matrix(3, &[(0, 1, 1e300), (1, 2, 1e-300), (2, 0, 0.125)])).remove(0);
        assert_eq!(b.status, BlockStatus::Productive);
        assert!((b.radius.unwrap() - 0.5).abs() < 1e-12);
        assert!(
            b.lower.unwrap() <= 0.500_000_000_000_01 && b.upper.unwrap() >= 0.499_999_999_999_99
        );
    }

    #[test]
    fn dense_positive_rank_one_has_perron_bounds() {
        let mut entries = Vec::new();
        for (i, u) in [1.0, 2.0, 4.0].iter().enumerate() {
            for j in 0..3 {
                entries.push((i32::try_from(i).unwrap(), j, u * 0.05));
            }
        }
        let b = analyze(&matrix(3, &entries)).remove(0);
        assert_eq!(b.status, BlockStatus::Productive);
        assert!(b.lower.unwrap() <= 0.35 && b.upper.unwrap() >= 0.35);
        assert!((b.scales[2] / b.scales[0] - 4.0).abs() < 1e-10);
    }

    #[test]
    fn internal_signed_cycle_is_not_an_absolute_value_model() {
        let b = analyze(&matrix(3, &[(0, 1, 0.2), (1, 2, -0.3), (2, 0, 0.4)])).remove(0);
        assert_eq!(b.status, BlockStatus::Signed);
        assert!(b.lower.is_none() && b.upper.is_none() && b.scales.is_empty());
        let t = matrix(2, &[(1, 0, -3.0)]);
        let blocks = analyze(&t);
        check_order(&t, &blocks);
        assert!(blocks.iter().all(|b| b.radius == Some(0.0)));
    }

    #[test]
    fn overflowing_radius_or_unrepresentable_scaling_stays_unresolved() {
        let b = analyze(&matrix(
            2,
            &[(0, 0, 1e308), (0, 1, 1e308), (1, 0, 1e308), (1, 1, 1e308)],
        ))
        .remove(0);
        assert_eq!(b.status, BlockStatus::Unresolved);
        assert!(b.upper.is_none() && b.scales.is_empty());
        let edges: Vec<_> = (0..10)
            .map(|i| ((i + 1) % 10, i, if i < 5 { 1e300 } else { 1e-300 }))
            .collect();
        let b = analyze(&matrix(10, &edges)).remove(0);
        assert_eq!(b.status, BlockStatus::Unresolved);
        assert_eq!(b.scales, []);
    }

    #[test]
    fn outward_terms_keep_subnormals_and_avoid_intermediate_overflow() {
        for (a, x, y) in [
            (f64::from_bits(1), f64::MAX, 1.0),
            (1e300, 1e150, 1e150),
            (1e-300, 1e-150, 1e-150),
            (1.0, 1.0, 1.0),
        ] {
            let (lo, hi) = term(a, x, y);
            assert!(lo <= hi && lo >= 0.0);
            if a.to_bits() == 1.0_f64.to_bits() {
                assert_eq!((lo, hi), (1.0, 1.0));
            }
            if x.to_bits() == y.to_bits() {
                assert!(lo <= a && hi >= a);
            }
        }
    }
}
