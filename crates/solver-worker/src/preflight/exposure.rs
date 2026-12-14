//! Demand-specific, descriptive traversal shares on the unmodified graph.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use solver_core::{
    DataBuilder,
    productivity::{DirectionCheck, SupplyAnalysis, checked_product},
};
use std::collections::BTreeMap;
use uuid::Uuid;

use super::{Request, is_digest};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Assessment {
    Clean,
    Finding,
    Unchecked,
}

/// The diagnostic does not infer intrinsic defects or peer findings from
/// activity. The external assessment remains separately attributable.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NodeEvidence {
    pub process_idx: usize,
    pub process_id: Uuid,
    pub process_version: String,
    pub evidence_sha256: String,
    pub intrinsic: Assessment,
    pub peer: Assessment,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Triage {
    Unassessed,
    ProtectedHub,
    PrioritizeLocalFinding,
    LocalFinding,
    PeerAdvisory,
    NoFinding,
}

fn classify(high: bool, evidence: Option<&NodeEvidence>) -> Triage {
    use Assessment::{Clean, Finding, Unchecked};
    match evidence.map(|x| (x.intrinsic, x.peer)) {
        Some((Finding, _)) if high => Triage::PrioritizeLocalFinding,
        Some((Finding, _)) => Triage::LocalFinding,
        Some((_, Finding)) => Triage::PeerAdvisory,
        Some((Clean, Clean)) if high => Triage::ProtectedHub,
        Some((Clean, Clean)) => Triage::NoFinding,
        None | Some((Unchecked, _) | (_, Unchecked)) => Triage::Unassessed,
    }
}

#[derive(Debug, Serialize)]
struct Exposure {
    process_idx: usize,
    downstream_consumers: usize,
    activity: f64,
    peak_traversal_share: f64,
    triage: Triage,
}

#[derive(Debug, Serialize)]
struct Indicator {
    index: usize,
    score: f64,
    transpose: DirectionCheck,
    /// Traversal includes overlapping upstream and downstream paths.
    /// It must not be interpreted as additive impact attribution.
    top_absolute_shares: Vec<(usize, f64)>,
    omitted_nonzero: usize,
}

#[derive(Debug, Serialize)]
pub struct Verified {
    scaling_applied: bool,
    forward: DirectionCheck,
    inventory_nonzero: usize,
    indicators: Vec<Indicator>,
    exposure: Vec<Exposure>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum DiagnosticSolve {
    RejectedOperator,
    FactorizationFailed {
        reason: String,
    },
    SolveFailed {
        stage: String,
        reason: String,
        check: Option<DirectionCheck>,
    },
    Verified(Verified),
}

impl DiagnosticSolve {
    pub(super) fn failed(&self) -> bool {
        matches!(
            self,
            Self::FactorizationFailed { .. } | Self::SolveFailed { .. }
        )
    }
}

fn failure(stage: &str, reason: String, check: Option<DirectionCheck>) -> DiagnosticSolve {
    DiagnosticSolve::SolveFailed {
        stage: stage.into(),
        reason,
        check,
    }
}

fn metadata<'a>(
    input: &super::Frozen<'_>,
    request: &'a Request,
) -> Result<BTreeMap<usize, &'a NodeEvidence>> {
    let mut supplied = BTreeMap::new();
    for evidence in &request.node_evidence {
        let i = evidence.process_idx;
        // The preflight checks the index order of the whole supplied graph.
        let process = input
            .compiled_graph
            .as_ref()
            .and_then(|graph| graph.processes.get(i));
        ensure!(
            process.is_some_and(|v| v.process_id == evidence.process_id
                && v.process_version == evidence.process_version)
                && is_digest(&evidence.evidence_sha256)
                && supplied.insert(i, evidence).is_none(),
            "unbound or duplicate node evidence"
        );
    }
    Ok(supplied)
}

fn shares(
    values: &[f64],
    adjoint: &[f64],
    peaks: &mut [f64],
) -> Option<(Vec<(usize, f64)>, usize)> {
    let mut terms = Vec::new();
    let mut largest = 0.0_f64;
    for (idx, (&a, &b)) in values.iter().zip(adjoint).enumerate() {
        let amount = (a * b).abs();
        if !amount.is_finite() || (a != 0.0 && b != 0.0 && amount == 0.0) {
            return None;
        }
        if amount > 0.0 {
            terms.push((idx, amount));
            largest = largest.max(amount);
        }
    }
    let total = terms.iter().map(|(_, v)| v / largest).sum::<f64>();
    for (i, term) in &mut terms {
        *term = (*term / largest) / total;
        if !term.is_finite() || *term == 0.0 {
            return None;
        }
        peaks[*i] = peaks[*i].max(*term);
    }
    terms.sort_unstable_by(|(left, a), (right, b)| b.total_cmp(a).then(left.cmp(right)));
    let omitted = terms.len().saturating_sub(10);
    terms.truncate(10);
    Some((terms, omitted))
}

pub(super) fn diagnose(
    input: &super::Frozen<'_>,
    analysis: &SupplyAnalysis,
    request: &Request,
) -> Result<DiagnosticSolve> {
    let data = input.payload;
    let n = usize::try_from(data.process_count)?;
    let demand = checked_demand(request, n)?;
    let evidence = metadata(input, request)?;
    let built = DataBuilder::new(0.0).build(data)?;
    ensure!(
        built
            .b
            .values
            .iter()
            .chain(&built.c.values)
            .all(|x| x.is_finite()),
        "nonfinite inventory or method coefficient"
    );
    if !analysis.can_solve() {
        return Ok(DiagnosticSolve::RejectedOperator);
    }
    let solver = match analysis.factor() {
        Ok(v) => v,
        Err(reason) => return Ok(DiagnosticSolve::FactorizationFailed { reason }),
    };
    let forward = match solver.solve(&demand, false) {
        Ok(v) if v.check.passed => v,
        Ok(v) => {
            return Ok(failure(
                "forward",
                "activity or residual outside tolerance".into(),
                Some(v.check),
            ));
        }
        Err(reason) => return Ok(failure("forward", reason, None)),
    };
    let inventory = match checked_product(&built.b, &forward.values, false) {
        Ok(v) => v,
        Err(reason) => return Ok(failure("inventory", reason, None)),
    };
    let scores = match checked_product(&built.c, &inventory, false) {
        Ok(v) => v,
        Err(reason) => return Ok(failure("score", reason, None)),
    };
    // Compute B^T C^T one indicator at a time. Avoid a dense methods × processes matrix.
    let mut indicators = Vec::with_capacity(scores.len());
    let mut peaks = vec![0.0_f64; n];
    for (index, score) in scores.into_iter().enumerate() {
        let method = i32::try_from(index)?;
        let mut cf = vec![0.0; inventory.len()];
        for (f, window) in built.c.col_ptr.windows(2).enumerate() {
            let start = usize::try_from(window[0])?;
            let end = usize::try_from(window[1])?;
            if let Ok(offset) = built.c.row_idx[start..end].binary_search(&method) {
                cf[f] = built.c.values[start + offset];
            }
        }
        let stage = format!("transpose:{index}");
        let direct = match checked_product(&built.b, &cf, true) {
            Ok(v) => v,
            Err(reason) => return Ok(failure(&stage, reason, None)),
        };
        let adjoint = match solver.solve(&direct, true) {
            Ok(v) if v.check.passed => v,
            Ok(v) => {
                return Ok(failure(
                    &stage,
                    "adjoint or residual outside tolerance".into(),
                    Some(v.check),
                ));
            }
            Err(reason) => return Ok(failure(&stage, reason, None)),
        };
        let Some((top_absolute_shares, omitted_nonzero)) =
            shares(&forward.values, &adjoint.values, &mut peaks)
        else {
            return Ok(failure(
                &stage,
                "unrepresentable traversal share".into(),
                None,
            ));
        };
        indicators.push(Indicator {
            index,
            score,
            transpose: adjoint.check,
            top_absolute_shares,
            omitted_nonzero,
        });
    }
    let exposure = node_exposure(analysis, request, &evidence, &forward.values, &peaks);
    Ok(DiagnosticSolve::Verified(Verified {
        scaling_applied: solver.scaling_applied(),
        forward: forward.check,
        inventory_nonzero: inventory.iter().filter(|v| **v != 0.0).count(),
        indicators,
        exposure,
    }))
}

fn checked_demand(request: &Request, n: usize) -> Result<Vec<f64>> {
    let mut demand = vec![0.0; n];
    ensure!(
        !request.demand.is_empty(),
        "a nonempty positive diagnostic demand is required"
    );
    for &(i, value) in &request.demand {
        ensure!(
            i < n && demand[i] == 0.0 && value.is_finite() && value > 0.0,
            "invalid or duplicate demand"
        );
        demand[i] = value;
    }
    Ok(demand)
}

fn node_exposure(
    analysis: &SupplyAnalysis,
    request: &Request,
    evidence: &BTreeMap<usize, &NodeEvidence>,
    activities: &[f64],
    peaks: &[f64],
) -> Vec<Exposure> {
    analysis
        .downstream_counts()
        .into_iter()
        .enumerate()
        .map(|(i, consumers)| Exposure {
            process_idx: i,
            downstream_consumers: consumers,
            activity: activities[i],
            peak_traversal_share: peaks[i],
            triage: classify(
                consumers >= request.high_exposure_min_consumers,
                evidence.get(&i).copied(),
            ),
        })
        .collect()
}
