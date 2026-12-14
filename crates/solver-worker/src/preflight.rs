//! Explicit offline diagnostics. No path here rewrites provider decisions, coefficients or jobs.
mod exposure;
mod providers;

use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use solver_core::productivity::{BlockStatus, Component, RankProbe, SupplyAnalysis};
use uuid::Uuid;

use crate::{
    compiled_graph::{CompiledBalanceResolution, CompiledGraph},
    readiness::{
        FindingSeverity, MatrixReadinessInput, MatrixReadinessReport, ReadinessFinding,
        ReadinessStatus, verify_matrix_readiness,
    },
};

pub use self::exposure::{DiagnosticSolve, NodeEvidence};
pub use self::providers::{ProviderInputs, ProviderReport};

pub const REQUEST: &str = "matrix_preflight_request.v1";
struct Frozen<'a> {
    payload: &'a solver_core::ModelSparseData,
    compiled_graph: Option<&'a CompiledGraph>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Clear,
    Warning,
    Blocked,
}

const WARNING: f64 = 0.70;
const STRICT: f64 = 0.80;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    WarnOnly,
    Strict,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema_version: String,
    /// SHA-256 of the *file bytes*, including all provider and balance evidence.
    pub input_sha256: String,
    pub model_version: Uuid,
    pub policy: Policy,
    pub near_one_tolerance: f64,
    pub demand: Vec<(usize, f64)>,
    pub high_exposure_min_consumers: usize,
    #[serde(default)]
    pub provider_inputs: ProviderInputs,
    #[serde(default)]
    pub node_evidence: Vec<NodeEvidence>,
    /// Source-evidence identifiers indexed by the original signed-balance row.
    #[serde(default)]
    pub possible_reversals: Vec<Reversal>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reversal {
    pub balance_index: usize,
    pub evidence_sha256: String,
}

pub(super) fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|x| x.is_ascii_digit() || (b'a'..=b'f').contains(&x))
}

#[derive(Debug, Serialize)]
struct BlockEvidence {
    #[serde(flatten)]
    component: Component,
    warning: bool,
    strict_rejection: bool,
    near_one: bool,
    /// Indices of the exact frozen sparse entries and their optional signed exchanges.
    input_entries: Vec<usize>,
    balances: Vec<usize>,
}

#[derive(Debug, Serialize)]
pub struct PreflightReport {
    schema_version: &'static str,
    input_sha256: String,
    request_sha256: String,
    model_version: Uuid,
    policy: Policy,
    warning_threshold: f64,
    strict_threshold: f64,
    near_one_tolerance: f64,
    supply_entries: usize,
    negative_entries: usize,
    pub productivity_policy_outcome: Outcome,
    high_exposure_min_consumers: usize,
    node_evidence: Vec<NodeEvidence>,
    component_count: usize,
    warning_blocks: usize,
    strict_rejection_blocks: usize,
    nonproductive_blocks: usize,
    unsupported_blocks: usize,
    components: Vec<BlockEvidence>,
    balance_provenance_complete: bool,
    possible_reversals: Vec<Reversal>,
    provider_analysis: ProviderReport,
    rejected_operator_rank: Option<RankProbe>,
    diagnostic_solve: DiagnosticSolve,
}

/// The existing v2 report remains at its original locations. The extension
/// has an independent schema and is emitted only on explicit invocation.
#[derive(Debug, Serialize)]
pub struct ExtendedReport {
    #[serde(flatten)]
    pub readiness: MatrixReadinessReport,
    pub preflight: PreflightReport,
}

fn balance_key(b: &CompiledBalanceResolution) -> (i32, i32) {
    (b.balancing_process_idx, b.dependent_process_idx)
}

fn validate_balances(input: &Frozen<'_>, request: &Request) -> Result<bool> {
    let rows = input
        .compiled_graph
        .as_ref()
        .map_or(&[][..], |v| v.balance_resolutions.as_slice());
    let mut seen = std::collections::BTreeSet::new();
    for evidence in &request.possible_reversals {
        ensure!(
            evidence.balance_index < rows.len()
                && seen.insert(evidence.balance_index)
                && is_digest(&evidence.evidence_sha256),
            "invalid or ambiguous reversal citation"
        );
    }
    if rows.is_empty() {
        return Ok(input.payload.technosphere_entries.is_empty());
    }
    let mut frozen = BTreeMap::new();
    for e in &input.payload.technosphere_entries {
        *frozen.entry((e.row, e.col)).or_insert(0.0) += e.value;
    }
    let mut totals = BTreeMap::new();
    for b in rows {
        let k = balance_key(b);
        ensure!(
            frozen.contains_key(&k)
                && !b.residual_exchange_internal_id.trim().is_empty()
                && !b.balancing_reference_exchange_internal_id.is_empty()
                && !b.flow_version.is_empty()
                && b.reference_coefficient.is_finite()
                && b.reference_coefficient != 0.0
                && b.residual_coefficient.is_finite()
                && b.residual_coefficient != 0.0
                && b.routing_weight.is_finite()
                && b.routing_weight > 0.0
                && b.routing_weight <= 1.0
                && b.activity_requirement.is_finite()
                && b.activity_requirement != 0.0,
            "invalid balance witness"
        );
        let expected = -b.residual_coefficient * b.routing_weight / b.reference_coefficient;
        ensure!(
            close(expected, b.activity_requirement),
            "balance amount does not match the signed exchange"
        );
        *totals.entry(k).or_insert(0.0) += b.activity_requirement;
    }
    ensure!(
        totals.len() == frozen.len() && frozen.iter().all(|(k, &v)| close(totals[k], v)),
        "balance evidence differs from the frozen matrix"
    );
    Ok(true)
}

fn close(a: f64, b: f64) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= 1e-12 * a.abs().max(b.abs())
}

fn record_blocks(
    analysis: &SupplyAnalysis,
    input: &Frozen<'_>,
    tolerance: f64,
) -> Vec<BlockEvidence> {
    let mut owner =
        vec![0; usize::try_from(input.payload.process_count).expect("validated process count")];
    let mut rows = Vec::with_capacity(analysis.components().len());
    for (idx, c) in analysis.components().iter().enumerate() {
        for &member in &c.members {
            owner[member] = idx;
        }
        rows.push(BlockEvidence {
            component: c.clone(),
            // A bound crossing a threshold cannot certify a value below it.
            warning: c.upper.is_some_and(|rho| rho >= WARNING),
            strict_rejection: c.status != BlockStatus::Productive
                || c.upper.is_none_or(|rho| rho >= STRICT),
            near_one: c
                .lower
                .zip(c.upper)
                .is_some_and(|(lo, hi)| lo <= 1.0 + tolerance && hi >= 1.0 - tolerance),
            input_entries: Vec::new(),
            balances: Vec::new(),
        });
    }
    let within = |provider: i32, consumer: i32| {
        let a = owner[usize::try_from(provider).expect("validated row")];
        let b = owner[usize::try_from(consumer).expect("validated column")];
        (a == b).then_some(a)
    };
    for (i, e) in input.payload.technosphere_entries.iter().enumerate() {
        if let Some(block) = within(e.row, e.col) {
            rows[block].input_entries.push(i);
        }
    }
    if let Some(graph) = &input.compiled_graph {
        for (i, b) in graph.balance_resolutions.iter().enumerate() {
            if let Some(block) = within(b.balancing_process_idx, b.dependent_process_idx) {
                rows[block].balances.push(i);
            }
        }
    }
    rows
}

fn record_finding(
    report: &mut MatrixReadinessReport,
    code: &str,
    message: &str,
    block: bool,
    count: usize,
) {
    let issue = ReadinessFinding {
        code: code.to_owned(),
        message: message.to_owned(),
        severity: if block {
            FindingSeverity::Blocker
        } else {
            FindingSeverity::Warning
        },
        details: serde_json::json!({"count":count}),
    };
    if block {
        report.status = ReadinessStatus::Failed;
        report.blockers.push(issue.clone());
        "review_preflight_then_recheck".clone_into(&mut report.next_action);
    } else if report.blockers.is_empty() {
        "manual_review_warnings".clone_into(&mut report.next_action);
    }
    report.findings.push(issue);
}

/// Use the actual readiness file as the only numerical input. The companion
/// request is allowed to contribute metadata and a diagnostic demand, never a
/// replacement matrix. Legacy consumers continue to use `verify_matrix_readiness`.
pub fn inspect(input_bytes: &[u8], request_bytes: &[u8]) -> Result<ExtendedReport> {
    let input: MatrixReadinessInput = serde_json::from_slice(input_bytes)?;
    let scale = &input.coverage.matrix_scale;
    ensure!(
        input.schema_version == "matrix_readiness_input.v2"
            && input.policy.run_factorization
            && i64::from(input.payload.process_count) == scale.process_count
            && i64::from(input.payload.flow_count) == scale.flow_count
            && i64::from(input.payload.impact_count) == scale.impact_count,
        "preflight needs consistent v2 coverage and the original factorization checks"
    );
    let frozen = Frozen {
        payload: &input.payload,
        compiled_graph: input.compiled_graph.as_ref(),
    };
    let preflight = analyze(&frozen, input_bytes, request_bytes)?;
    // LU readiness remains independent of productivity and solve acceptance.
    let mut readiness = verify_matrix_readiness(&input);
    append_findings(&mut readiness, &preflight);
    Ok(ExtendedReport {
        readiness,
        preflight,
    })
}

/// Diagnose a retained sparse payload without inventing coverage, configuration,
/// provenance or a publication verdict for a snapshot with no compiled graph.
pub fn inspect_sparse(input_bytes: &[u8], request_bytes: &[u8]) -> Result<PreflightReport> {
    let payload = serde_json::from_slice(input_bytes)?;
    analyze(
        &Frozen {
            payload: &payload,
            compiled_graph: None,
        },
        input_bytes,
        request_bytes,
    )
}

fn analyze(
    input: &Frozen<'_>,
    input_bytes: &[u8],
    request_bytes: &[u8],
) -> Result<PreflightReport> {
    let request: Request = serde_json::from_slice(request_bytes)?;
    ensure!(
        request.schema_version == REQUEST
            && request.input_sha256 == hex::encode(Sha256::digest(input_bytes))
            && request.model_version == input.payload.model_version,
        "preflight evidence binding differs"
    );
    ensure!(
        request.near_one_tolerance.is_finite()
            && (0.0..1.0).contains(&request.near_one_tolerance)
            && request.high_exposure_min_consumers > 0,
        "invalid preflight settings"
    );
    let analysis = SupplyAnalysis::inspect(input.payload).map_err(anyhow::Error::msg)?;
    let balance_provenance_complete = validate_balances(input, &request)?;
    let components = record_blocks(&analysis, input, request.near_one_tolerance);
    let warning_blocks = components.iter().filter(|c| c.warning).count();
    let strict_rejection_blocks = components.iter().filter(|c| c.strict_rejection).count();
    let nonproductive_blocks = components
        .iter()
        .filter(|c| c.component.status == BlockStatus::Nonproductive)
        .count();
    let unsupported_blocks = components
        .iter()
        .filter(|c| {
            matches!(
                c.component.status,
                BlockStatus::Unresolved | BlockStatus::Signed
            )
        })
        .count();
    let negative_entries = analysis.negative_entries();
    let provider_analysis = providers::compare(input, &request.provider_inputs)?;
    let diagnostic_solve = exposure::diagnose(input, &analysis, &request)?;
    let rejected_operator_rank = (!analysis.can_solve()).then(|| analysis.rank_probe());
    let reject = strict_rejection_blocks > 0 || negative_entries > 0 || diagnostic_solve.failed();
    let productivity_policy_outcome = if reject && request.policy == Policy::Strict {
        Outcome::Blocked
    } else if reject || warning_blocks > 0 {
        Outcome::Warning
    } else {
        Outcome::Clear
    };
    Ok(PreflightReport {
        productivity_policy_outcome,
        high_exposure_min_consumers: request.high_exposure_min_consumers,
        node_evidence: request.node_evidence,
        schema_version: "matrix_preflight_report.v1",
        request_sha256: hex::encode(Sha256::digest(request_bytes)),
        model_version: request.model_version,
        input_sha256: request.input_sha256,
        policy: request.policy,
        warning_threshold: WARNING,
        strict_threshold: STRICT,
        near_one_tolerance: request.near_one_tolerance,
        supply_entries: input.payload.technosphere_entries.len(),
        negative_entries,
        component_count: components.len(),
        warning_blocks,
        strict_rejection_blocks,
        nonproductive_blocks,
        unsupported_blocks,
        components,
        balance_provenance_complete,
        possible_reversals: request.possible_reversals,
        provider_analysis,
        rejected_operator_rank,
        diagnostic_solve,
    })
}

fn append_findings(readiness: &mut MatrixReadinessReport, p: &PreflightReport) {
    let strict = p.policy == Policy::Strict;
    let checks = [
        (
            p.warning_blocks,
            false,
            "productivity_warning",
            "Supply feedback reaches the warning threshold.",
        ),
        (
            p.strict_rejection_blocks,
            strict,
            "productivity_not_certified",
            "Supply blocks cannot meet strict productivity policy.",
        ),
        (
            p.negative_entries,
            strict,
            "signed_supply_unsupported",
            "Signed supply entries require a different diagnostic.",
        ),
        (
            usize::from(p.diagnostic_solve.failed()),
            strict,
            "diagnostic_solve_failed",
            "The independent activity or residual check failed.",
        ),
        (
            usize::from(!p.balance_provenance_complete),
            false,
            "balance_provenance_missing",
            "Signed exchange provenance was unavailable.",
        ),
        (
            usize::from(!p.provider_analysis.decisions_available && p.supply_entries > 0),
            false,
            "provider_decisions_missing",
            "No frozen provider decisions were available for the supply entries.",
        ),
        (
            p.provider_analysis.changed_count,
            false,
            "volume_weights_differ",
            "Diagnostic shares differ from frozen choices. No provider was changed.",
        ),
        (
            p.provider_analysis.incomplete_tiers,
            false,
            "volume_tier_incomplete",
            "One or more providers lack comparable annual evidence.",
        ),
        (
            p.provider_analysis.unresolved,
            false,
            "volume_evidence_unresolved",
            "Unresolved decisions were not assigned diagnostic weights.",
        ),
    ];
    for (n, block, code, message) in checks {
        if n > 0 {
            record_finding(readiness, code, message, block, n);
        }
    }
}
