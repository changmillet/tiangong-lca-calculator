//! Signed routed-diagonal facts and bounded provenance; not a generic LU restriction.
use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use solver_core::SparseTriplet;
use uuid::Uuid;

use crate::{
    calculation_bundle::validate_version,
    compiled_graph::{
        CompiledExchangeDirection, CompiledGraph,
        CompiledProviderCandidateEligibility as Eligibility, CompiledProviderDecision,
        CompiledReferencePort, CompiledSourceFlowType,
    },
    graph_types::ScopeProcessPartition,
};

pub const DEFAULT_DIAGONAL_EPSILON: f64 = 1e-12;
pub const DEFAULT_SELF_LOOP_CUTOFF: f64 = 0.999_999;
const LIMIT: usize = 8;

#[derive(Debug, Clone, Serialize)]
pub struct ExchangeEvidence {
    pub flow_id: Uuid,
    pub flow_version: String,
    pub exchange_internal_id: String,
    pub reference_exchange_internal_id: String,
    pub raw_self_ratio: f64,
    pub routing_weight: f64,
    pub activity_requirement: f64,
    pub provider_count: Option<usize>,
    pub candidate_provider_count: Option<i32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcessEvidence {
    pub process_idx: i32,
    pub process_id: Option<Uuid>,
    pub version: Option<String>,
    pub flow_id: Option<Uuid>,
    pub flow_version: Option<String>,
    pub a_diag: f64,
    pub m_diag: f64,
    pub identity_evidence_available: bool,
    pub exchange_evidence_complete: bool,
    pub exchange_count: Option<usize>,
    pub exchanges_truncated: Option<usize>,
    pub exchanges: Vec<ExchangeEvidence>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Examples {
    pub total_count: i64,
    pub redacted_count: i64,
    pub truncated_count: i64,
    pub examples: Vec<ProcessEvidence>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiagonalReport {
    pub epsilon: f64,
    pub self_loop_cutoff: f64,
    pub m_non_positive_diagonal_count: Option<i64>,
    pub m_negative_diagonal_count: Option<i64>,
    pub m_min_diagonal: Option<f64>,
    pub near_positive_diagonal_count: Option<i64>,
    pub diluted_self_process_count: Option<i64>,
    pub raw_self_ratio_evidence_complete: bool,
    pub invalid_reason: Option<&'static str>,
    pub non_positive: Examples,
    pub near_positive: Examples,
    pub diluted_self: Examples,
    pub negative_self_magnitude: Examples,
}

fn close(a: f64, b: f64) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= 1e-12 * a.abs().max(b.abs())
}

fn valid_port(p: &CompiledReferencePort) -> bool {
    let signed = match p.raw_direction {
        CompiledExchangeDirection::Input => -p.raw_amount,
        CompiledExchangeDirection::Output => p.raw_amount,
    };
    !p.flow_id.is_nil()
        && validate_version(&p.flow_version, "reference flow version").is_ok()
        && !p.reference_exchange_internal_id.trim().is_empty()
        && matches!(
            p.source_flow_type,
            CompiledSourceFlowType::Product | CompiledSourceFlowType::Waste
        )
        && signed.is_finite()
        && signed != 0.0
        && close(signed, p.signed_raw_coefficient)
        && close(p.coefficient, signed / signed.abs())
}

fn ports(graph: &CompiledGraph) -> BTreeMap<i32, Option<&CompiledReferencePort>> {
    let mut ports = BTreeMap::new();
    for p in &graph.reference_ports {
        match ports.entry(p.process_idx) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(valid_port(p).then_some(p));
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                entry.insert(None);
            }
        }
    }
    ports
}

fn witness_valid(
    b: &crate::compiled_graph::CompiledBalanceResolution,
    port: &CompiledReferencePort,
) -> bool {
    let raw = -b.residual_coefficient / b.reference_coefficient;
    let expected = raw * b.routing_weight;
    b.flow_id == port.flow_id
        && b.flow_version == port.flow_version
        && b.balancing_reference_exchange_internal_id == port.reference_exchange_internal_id
        && close(b.reference_coefficient, port.coefficient)
        && b.residual_coefficient.is_finite()
        && raw.is_finite()
        && expected.is_finite()
        && !(raw != 0.0 && b.routing_weight > 0.0 && expected == 0.0)
        && b.routing_weight.is_finite()
        && b.routing_weight > 0.0
        && b.routing_weight <= 1.0
        && !b.residual_exchange_internal_id.trim().is_empty()
        && close(expected, b.activity_requirement)
}

fn valid_axis(graph: &CompiledGraph, count: i32) -> bool {
    let mut identities = BTreeSet::new();
    usize::try_from(count).ok() == Some(graph.processes.len())
        && graph.processes.iter().enumerate().all(|(i, p)| {
            usize::try_from(p.process_idx).ok() == Some(i)
                && !p.process_id.is_nil()
                && validate_version(&p.process_version, "process version").is_ok()
                && identities.insert((p.process_id, &p.process_version))
        })
}

fn sample(list: &mut Examples, idx: i32, a: f64, graph: Option<&CompiledGraph>, axis_valid: bool) {
    list.total_count += 1;
    let raw_process =
        graph.and_then(|g| usize::try_from(idx).ok().and_then(|i| g.processes.get(i)));
    // Test privacy before version/axis validation. A malformed private row must
    // not turn into an apparently unclassified public matrix sample.
    if graph.is_some()
        && (!axis_valid
            || raw_process.is_some_and(|p| p.partition == ScopeProcessPartition::Private))
    {
        list.redacted_count += 1;
        return;
    }
    let process = raw_process.filter(|p| p.process_idx == idx && !p.process_version.is_empty());
    if list.examples.len() == LIMIT {
        list.truncated_count += 1;
        return;
    }
    list.examples.push(ProcessEvidence {
        process_idx: idx,
        process_id: process.map(|p| p.process_id),
        version: process.map(|p| p.process_version.clone()),
        flow_id: None,
        flow_version: None,
        a_diag: a,
        m_diag: 1.0 - a,
        identity_evidence_available: process.is_some(),
        exchange_evidence_complete: false,
        exchange_count: None,
        exchanges_truncated: None,
        exchanges: Vec::new(),
    });
}

/// Candidate counts include sign-eligible references *before* lineage filtering.
/// A decision can also carry rejected candidates as diagnostic evidence.
fn consistent_counts(graph: &CompiledGraph, d: &CompiledProviderDecision) -> bool {
    if d.failure_reason.is_some()
        || d.resolution_strategy.is_none()
        || usize::try_from(d.matched_provider_count).ok() != Some(d.allocations.len())
    {
        return false;
    }
    let mut before_lineage = BTreeSet::new();
    let mut eligible = BTreeSet::new();
    for c in &d.candidates {
        if !matches!(
            c.eligibility,
            Eligibility::AcceptedOppositeSignReference
                | Eligibility::AcceptedAvoidedBurdenReference
                | Eligibility::AcceptedReferenceOutput
        ) {
            continue;
        }
        let Some(actual) = usize::try_from(c.provider_idx)
            .ok()
            .and_then(|i| graph.processes.get(i))
        else {
            return false;
        };
        if !c.output_exchange_is_reference
            || actual.process_id != c.provider_id
            || actual.process_version != c.provider_version
            || !before_lineage.insert(c.provider_idx)
        {
            return false;
        }
        if c.lineage_rejection_reason.is_none() {
            eligible.insert(c.provider_idx);
        }
    }
    usize::try_from(d.candidate_provider_count).ok() == Some(before_lineage.len())
        && d.allocations
            .iter()
            .all(|a| a.weight.is_finite() && a.weight > 0.0 && eligible.remove(&a.provider_idx))
        && close(d.allocations.iter().map(|a| a.weight).sum(), 1.0)
}

fn add_provenance(
    list: &mut Examples,
    graph: &CompiledGraph,
    totals: &BTreeMap<i32, f64>,
    ports: &BTreeMap<i32, Option<&CompiledReferencePort>>,
) {
    for row in &mut list.examples {
        if !row.identity_evidence_available {
            continue;
        }
        let Some(Some(port)) = ports.get(&row.process_idx) else {
            continue;
        };
        row.flow_id = Some(port.flow_id);
        row.flow_version = Some(port.flow_version.clone());
        row.exchange_evidence_complete = totals
            .get(&row.process_idx)
            .is_some_and(|&total| close(total, row.a_diag));
        if !row.exchange_evidence_complete {
            continue;
        }
        let mut selected = Vec::with_capacity(LIMIT + 1);
        let mut count = 0;
        for b in graph.balance_resolutions.iter().filter(|b| {
            b.dependent_process_idx == row.process_idx
                && b.balancing_process_idx == row.process_idx
                && witness_valid(b, port)
        }) {
            count += 1;
            selected.push(b);
            selected.sort_by(|a, b| {
                a.residual_exchange_internal_id
                    .cmp(&b.residual_exchange_internal_id)
                    .then(a.flow_id.cmp(&b.flow_id))
                    .then(a.flow_version.cmp(&b.flow_version))
                    .then(a.residual_coefficient.total_cmp(&b.residual_coefficient))
                    .then(a.routing_weight.total_cmp(&b.routing_weight))
            });
            selected.truncate(LIMIT);
        }
        row.exchange_count = Some(count);
        row.exchanges_truncated = Some(count - selected.len());
        for b in selected {
            let mut decisions = graph.provider_decisions.iter().filter(|d| {
                d.consumer_idx == row.process_idx
                    && d.flow_id == b.flow_id
                    && d.flow_version == b.flow_version
                    && d.allocations.iter().any(|a| {
                        a.provider_idx == row.process_idx && close(a.weight, b.routing_weight)
                    })
            });
            let one = decisions
                .next()
                .filter(|d| decisions.next().is_none() && consistent_counts(graph, d));
            row.exchanges.push(ExchangeEvidence {
                flow_id: b.flow_id,
                flow_version: b.flow_version.clone(),
                exchange_internal_id: b.residual_exchange_internal_id.clone(),
                reference_exchange_internal_id: b.balancing_reference_exchange_internal_id.clone(),
                raw_self_ratio: -b.residual_coefficient / b.reference_coefficient,
                routing_weight: b.routing_weight,
                activity_requirement: b.activity_requirement,
                provider_count: one.map(|d| d.allocations.len()),
                candidate_provider_count: one.map(|d| d.candidate_provider_count),
            });
        }
        row.exchanges.sort_by(|a, b| {
            a.exchange_internal_id
                .cmp(&b.exchange_internal_id)
                .then(a.flow_id.cmp(&b.flow_id))
                .then(a.flow_version.cmp(&b.flow_version))
        });
    }
}

struct SelfWitnesses {
    totals: BTreeMap<i32, f64>,
    raw_candidates: BTreeSet<i32>,
    complete: bool,
}

fn self_witnesses(
    graph: Option<&CompiledGraph>,
    ports: &BTreeMap<i32, Option<&CompiledReferencePort>>,
    diagonal: &BTreeMap<i32, f64>,
    process_count: i32,
    axis_valid: bool,
) -> SelfWitnesses {
    let mut complete = false;
    let mut totals = BTreeMap::<i32, f64>::new();
    let mut raw_candidates = BTreeSet::new();
    let mut invalid_witness = BTreeSet::new();
    if let Some(graph) = graph {
        for b in graph
            .balance_resolutions
            .iter()
            .filter(|b| b.dependent_process_idx == b.balancing_process_idx)
        {
            if !axis_valid
                || !ports
                    .get(&b.dependent_process_idx)
                    .and_then(|p| *p)
                    .is_some_and(|p| witness_valid(b, p))
            {
                invalid_witness.insert(b.dependent_process_idx);
                continue;
            }
            *totals.entry(b.dependent_process_idx).or_default() += b.activity_requirement;
            if -b.residual_coefficient / b.reference_coefficient >= 1.0 && b.routing_weight < 1.0 {
                raw_candidates.insert(b.dependent_process_idx);
            }
        }
        totals.retain(|idx, total| !invalid_witness.contains(idx) && total.is_finite());
        complete = axis_valid
            && usize::try_from(process_count).ok() == Some(ports.len())
            && ports.values().all(Option::is_some)
            && diagonal
                .iter()
                .all(|(i, a)| close(*a, totals.get(i).copied().unwrap_or(0.0)))
            && totals.iter().all(|(i, a)| {
                (0..process_count).contains(i) && close(*a, diagonal.get(i).copied().unwrap_or(0.0))
            })
            && invalid_witness.is_empty();
    }
    SelfWitnesses {
        totals,
        raw_candidates,
        complete,
    }
}

/// Reads the actual aggregated diagonal, including all signed credit terms.
/// Missing legacy graph/provenance is unknown, never an invented zero count.
#[must_use]
pub fn inspect(
    process_count: i32,
    entries: &[SparseTriplet],
    epsilon: f64,
    cutoff: f64,
    graph: Option<&CompiledGraph>,
) -> DiagonalReport {
    let mut report = DiagonalReport {
        epsilon,
        self_loop_cutoff: cutoff,
        m_non_positive_diagonal_count: None,
        m_negative_diagonal_count: None,
        m_min_diagonal: None,
        near_positive_diagonal_count: None,
        diluted_self_process_count: None,
        raw_self_ratio_evidence_complete: false,
        invalid_reason: None,
        non_positive: Examples::default(),
        near_positive: Examples::default(),
        diluted_self: Examples::default(),
        negative_self_magnitude: Examples::default(),
    };
    if process_count < 0
        || !epsilon.is_finite()
        || epsilon < 0.0
        || !cutoff.is_finite()
        || cutoff < 0.0
    {
        report.invalid_reason = Some("invalid diagonal dimensions or tolerance");
        return report;
    }
    let mut diagonal = BTreeMap::<i32, f64>::new();
    for e in entries.iter().filter(|e| e.row == e.col) {
        if !(0..process_count).contains(&e.row) || !e.value.is_finite() {
            report.invalid_reason = Some("invalid routed diagonal entry");
            return report;
        }
        *diagonal.entry(e.row).or_default() += e.value;
    }
    if diagonal.values().any(|x| !x.is_finite()) {
        report.invalid_reason = Some("nonfinite aggregated routed diagonal");
        return report;
    }
    let axis_valid = graph.is_some_and(|g| valid_axis(g, process_count));
    let ports = graph.map(ports).unwrap_or_default();
    let witnesses = self_witnesses(graph, &ports, &diagonal, process_count, axis_valid);
    report.raw_self_ratio_evidence_complete = witnesses.complete;
    let (mut negative, mut nonpositive, mut near) = (0_i64, 0_i64, 0_i64);
    let mut minimum = f64::INFINITY;
    for idx in 0..process_count {
        let a = diagonal.get(&idx).copied().unwrap_or(0.0);
        let m = 1.0 - a;
        minimum = minimum.min(m);
        if a < 0.0 && a.abs() >= cutoff {
            sample(
                &mut report.negative_self_magnitude,
                idx,
                a,
                graph,
                axis_valid,
            );
        }
        negative += i64::from(m < 0.0);
        if m <= epsilon {
            nonpositive += 1;
            sample(&mut report.non_positive, idx, a, graph, axis_valid);
        } else if a >= cutoff {
            near += 1;
            sample(&mut report.near_positive, idx, a, graph, axis_valid);
        }
        if m > epsilon
            && witnesses.raw_candidates.contains(&idx)
            && witnesses
                .totals
                .get(&idx)
                .is_some_and(|total| close(*total, a))
        {
            sample(&mut report.diluted_self, idx, a, graph, axis_valid);
        }
    }
    report.m_non_positive_diagonal_count = Some(nonpositive);
    report.m_negative_diagonal_count = Some(negative);
    report.m_min_diagonal = minimum.is_finite().then_some(minimum);
    report.near_positive_diagonal_count = Some(near);
    if report.raw_self_ratio_evidence_complete {
        report.diluted_self_process_count = Some(report.diluted_self.total_count);
    }
    if let Some(graph) = graph {
        add_provenance(&mut report.non_positive, graph, &witnesses.totals, &ports);
        add_provenance(&mut report.near_positive, graph, &witnesses.totals, &ports);
        add_provenance(&mut report.diluted_self, graph, &witnesses.totals, &ports);
        add_provenance(
            &mut report.negative_self_magnitude,
            graph,
            &witnesses.totals,
            &ports,
        );
    }
    report
}
