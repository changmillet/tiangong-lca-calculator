//! Optional diagnostics on a frozen provider-by-consumer operator.

use serde::Serialize;
use suitesparse_ffi::CscMatrix;

mod blocks;
mod solve;
pub use solve::checked_product;

/// Compact diagnosis of a strongly connected block of the supply matrix T.
#[derive(Clone, Debug, Serialize)]
pub struct Component {
    /// Original process indices. Components are topologically ordered, consumers first.
    pub members: Vec<usize>,
    /// Status with respect to the nonnegative supply model.
    pub status: BlockStatus,
    /// Numerical bounds and estimate, omitted for unsupported signed blocks.
    pub lower: Option<f64>,
    pub upper: Option<f64>,
    pub radius: Option<f64>,
    pub iterations: usize,
    /// Positive right Perron scaling aligned with members for solvable blocks.
    #[serde(skip)]
    pub(crate) scales: Vec<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockStatus {
    Productive,
    Nonproductive,
    Signed,
    Unresolved,
}

#[derive(Clone, Debug, Serialize)]
pub struct DirectionCheck {
    pub max_backward_error: f64,
    pub min_activity: f64,
    pub nonfinite_count: usize,
    pub passed: bool,
}

pub struct CheckedSolution {
    pub values: Vec<f64>,
    pub check: DirectionCheck,
}

use crate::ModelSparseData;
use suitesparse_ffi::{MatrixTriplet, UmfpackError, UmfpackFactorization, UmfpackNumericOptions};

/// The LU result does not establish the productivity of an operator.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RankProbe {
    Invertible,
    Singular,
    Failed(String),
}

/// Private operator and its decomposition. A caller cannot replace the
/// partition or Perron vector between inspection and diagnostic solves.
pub struct SupplyAnalysis {
    supply: CscMatrix,
    components: Vec<Component>,
    negative_entries: usize,
}

fn supply_matrix(data: &ModelSparseData) -> Result<CscMatrix, String> {
    let n = data.process_count;
    if data
        .technosphere_entries
        .iter()
        .any(|e| !e.value.is_finite())
    {
        return Err("non-finite supply entry".into());
    }
    let entries = data.technosphere_entries.iter().map(|e| MatrixTriplet {
        row: e.row,
        col: e.col,
        value: e.value,
    });
    // The exporter may split one balance between several contributing exchanges.
    // Match the frozen CSC summation order. Never prune a small but existing link.
    let t = CscMatrix::from_triplet_iter(n, n, entries, 0.0).map_err(|e| e.to_string())?;
    if t.values.iter().any(|v| !v.is_finite()) {
        return Err("non-finite combined supply entry".into());
    }
    Ok(t)
}

impl SupplyAnalysis {
    /// Inspect a square T, with rows as providers and columns as consumers.
    /// No factorization is attempted until after this analysis returns.
    pub fn inspect(data: &ModelSparseData) -> Result<Self, String> {
        let supply = supply_matrix(data)?;
        let components = blocks::analyze(&supply);
        let negative_entries = supply.values.iter().filter(|v| **v < 0.0).count();
        Ok(Self {
            supply,
            components,
            negative_entries,
        })
    }

    #[must_use]
    pub fn components(&self) -> &[Component] {
        &self.components
    }

    /// Includes signed edges *between* otherwise nonnegative components.
    #[must_use]
    pub fn negative_entries(&self) -> usize {
        self.negative_entries
    }

    /// Operates only on the complete, unmodified supply network.
    #[must_use]
    pub fn can_solve(&self) -> bool {
        self.negative_entries == 0
            && self
                .components
                .iter()
                .all(|c| c.status == BlockStatus::Productive)
    }

    /// Probe rank for a rejected graph, without computing or publishing an activity.
    #[must_use]
    pub fn rank_probe(&self) -> RankProbe {
        let t = &self.supply;
        let entries = (0..t.ncols)
            .flat_map(|column| {
                let c = usize::try_from(column).expect("nonnegative CSC column");
                let start = usize::try_from(t.col_ptr[c]).expect("validated CSC offset");
                let end = usize::try_from(t.col_ptr[c + 1]).expect("validated CSC offset");
                (start..end).map(move |i| MatrixTriplet {
                    row: t.row_idx[i],
                    col: column,
                    value: -t.values[i],
                })
            })
            .chain((0..t.ncols).map(|i| MatrixTriplet {
                row: i,
                col: i,
                value: 1.0,
            }));
        let result = CscMatrix::from_triplet_iter(t.nrows, t.ncols, entries, 0.0)
            .map_err(UmfpackError::from)
            .and_then(|m| UmfpackFactorization::factorize(m, UmfpackNumericOptions::default()));
        match result {
            Ok(_) => RankProbe::Invertible,
            Err(UmfpackError::SingularMatrix) => RankProbe::Singular,
            Err(e) => RankProbe::Failed(e.to_string()),
        }
    }

    /// Compute counts of *other* demands reaching each process, including
    /// indirect consumers. Propagate 64 sources together over the condensation
    /// DAG instead of keeping a dense transitive closure or counting paths.
    #[must_use]
    pub fn downstream_counts(&self) -> Vec<usize> {
        let t = &self.supply;
        let n = t.col_ptr.len() - 1;
        let mut owner = vec![0; n];
        for (block, c) in self.components.iter().enumerate() {
            for &member in &c.members {
                owner[member] = block;
            }
        }
        let mut counts = vec![0; self.components.len()];
        let mut mask = vec![0u64; self.components.len()];
        for group in owner.chunks(64) {
            mask.fill(0);
            for (bit, &component) in group.iter().enumerate() {
                mask[component] |= 1 << bit;
            }
            for (index, component) in self.components.iter().enumerate() {
                let bits = mask[index];
                if bits == 0 {
                    continue;
                }
                counts[index] += bits.count_ones() as usize;
                for &column in &component.members {
                    let first = usize::try_from(t.col_ptr[column]).expect("validated CSC offset");
                    let end = usize::try_from(t.col_ptr[column + 1]).expect("validated CSC offset");
                    for &row in &t.row_idx[first..end] {
                        let provider = owner[usize::try_from(row).expect("validated provider")];
                        debug_assert!(provider >= index);
                        mask[provider] |= bits;
                    }
                }
            }
        }
        owner.into_iter().map(|i| counts[i] - 1).collect()
    }

    /// Factor only certified productive, nonnegative blocks.
    pub fn factor(&self) -> Result<ProductiveSolver, String> {
        if !self.can_solve() {
            return Err("supply operator is not certified productive".into());
        }
        solve::BlockSolver::factor(&self.supply, &self.components).map(ProductiveSolver)
    }
}

pub struct ProductiveSolver(solve::BlockSolver);

impl ProductiveSolver {
    #[must_use]
    pub fn scaling_applied(&self) -> bool {
        self.0.scaling_applied()
    }

    pub fn solve(&self, rhs: &[f64], transpose: bool) -> Result<CheckedSolution, String> {
        self.0.solve(rhs, transpose)
    }
}
