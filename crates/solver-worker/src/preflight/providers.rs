//! Compare the frozen provider allocation against an explicitly supplied annual basis.
//! Never reinterpret the old unit-free numeric prefix as observed production.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{close, is_digest};
use crate::{
    calculation_bundle::validate_version,
    compiled_graph::{
        CompiledExchangeDirection, CompiledGraph, CompiledProcess,
        CompiledProviderCandidateEligibility as Eligibility, CompiledProviderDecision as Decision,
        CompiledProviderGeographyTier as Tier, CompiledProviderResolutionStrategy as Strategy,
        CompiledProviderSupplyRegionSource as Anchor, CompiledReferencePort,
    },
    provider_geography::{
        normalize_usable_supply_region_location as normalize, provider_geography_tier as geography,
        provider_geography_tier_rank as rank,
    },
    provider_volume::{self, Eligibility as VolumeEligibility, VolumeSplit},
    signed_flow::{SignedFlowDirection, normalize_reference_coefficient, signed_coefficient},
};

#[derive(Default, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderInputs {
    #[serde(default)]
    pub units: Vec<FlowUnit>,
    #[serde(default)]
    pub observations: Vec<Observation>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlowUnit {
    flow_id: Uuid,
    flow_version: String,
    reference_unit: String,
    /// Digest of the source unit chain, not evidence of its scientific approval.
    evidence_sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    process_idx: i32,
    process_id: Uuid,
    process_version: String,
    evidence_sha256: String,
    annual_volume: Value,
}

#[derive(Debug, Serialize)]
pub struct ProviderReport {
    graph_available: bool,
    pub(super) decisions_available: bool,
    decisions: usize,
    assessed: usize,
    pub(super) unresolved: usize,
    pub(super) incomplete_tiers: usize,
    pub(super) changed_count: usize,
    pools: Vec<Pool>,
}

#[derive(Debug, Serialize)]
struct Pool {
    decision_index: usize,
    choice: Selection,
    geography: Option<Tier>,
    selected: Vec<(i32, VolumeEligibility)>,
    diagnostic_split: VolumeSplit,
    differs_from_frozen: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum Selection {
    ExplicitProvider,
    SelectedModelResult,
    SameModel,
    SameModelGeography,
    Geography,
    SingleProvider,
}

struct ContextIndex<'a> {
    graph: &'a CompiledGraph,
    ports: BTreeMap<i32, &'a CompiledReferencePort>,
    units: BTreeMap<(Uuid, &'a str), &'a str>,
    amounts: BTreeMap<i32, &'a Value>,
}

fn process(graph: &CompiledGraph, i: i32) -> Result<&CompiledProcess> {
    graph
        .processes
        .get(usize::try_from(i)?)
        .context("process index out of range")
}

fn bind<'a>(graph: &'a CompiledGraph, data: &'a ProviderInputs) -> Result<ContextIndex<'a>> {
    let mut ports = BTreeMap::new();
    let mut flow_keys = BTreeSet::new();
    for port in &graph.reference_ports {
        process(graph, port.process_idx)?;
        validate_version(&port.flow_version, "reference flow version")?;
        let direction = match port.raw_direction {
            CompiledExchangeDirection::Input => SignedFlowDirection::Input,
            CompiledExchangeDirection::Output => SignedFlowDirection::Output,
        };
        let raw = signed_coefficient(direction, port.raw_amount)?;
        let pivot = normalize_reference_coefficient(raw)?;
        ensure!(
            raw.to_bits() == port.signed_raw_coefficient.to_bits()
                && close(port.coefficient, pivot.coefficient)
                && !port.flow_id.is_nil()
                && !port.reference_exchange_internal_id.trim().is_empty()
                && ports.insert(port.process_idx, port).is_none(),
            "invalid or duplicate reference port"
        );
        flow_keys.insert((port.flow_id, port.flow_version.as_str()));
    }
    validate_routes(graph, &ports)?;
    let mut units = BTreeMap::new();
    for unit in &data.units {
        let key = (unit.flow_id, unit.flow_version.as_str());
        ensure!(
            flow_keys.contains(&key)
                && is_digest(&unit.evidence_sha256)
                && !unit.reference_unit.trim().is_empty()
                && units.insert(key, unit.reference_unit.as_str()).is_none(),
            "invalid, unrelated or duplicate unit evidence"
        );
    }
    let mut amounts = BTreeMap::new();
    for item in &data.observations {
        let entry = process(graph, item.process_idx)?;
        ensure!(
            item.process_id == entry.process_id
                && item.process_version == entry.process_version
                && ports.contains_key(&item.process_idx)
                && is_digest(&item.evidence_sha256)
                && amounts
                    .insert(item.process_idx, &item.annual_volume)
                    .is_none(),
            "unbound or duplicate annual observation"
        );
    }
    Ok(ContextIndex {
        graph,
        ports,
        units,
        amounts,
    })
}

/// The decision format does not carry the residual exchange ID. Compare
/// multiplicities, including the exact recorded share. Never infer a unique
/// exchange-to-decision pairing just from a consumer and a flow.
fn validate_routes(
    graph: &CompiledGraph,
    ports: &BTreeMap<i32, &CompiledReferencePort>,
) -> Result<()> {
    let mut routes = Vec::new();
    for b in &graph.balance_resolutions {
        process(graph, b.dependent_process_idx)?;
        let port = ports
            .get(&b.balancing_process_idx)
            .context("balance lacks its reference port")?;
        ensure!(
            b.flow_id == port.flow_id
                && b.flow_version == port.flow_version
                && b.balancing_reference_exchange_internal_id
                    == port.reference_exchange_internal_id
                && b.reference_coefficient.to_bits() == port.coefficient.to_bits(),
            "balance and reference port disagree"
        );
        routes.push((
            b.dependent_process_idx,
            b.balancing_process_idx,
            b.flow_id,
            &b.flow_version,
            b.routing_weight.to_bits(),
            b.activity_requirement.is_sign_negative(),
        ));
    }
    if !graph.provider_decisions.is_empty() {
        let mut allocated = Vec::new();
        for row in &graph.provider_decisions {
            process(graph, row.consumer_idx)?;
            validate_version(&row.flow_version, "decision flow version")?;
            ensure!(
                !row.flow_id.is_nil()
                    && usize::try_from(row.matched_provider_count)? == row.allocations.len()
                    && row.failure_reason.is_some() == row.allocations.is_empty()
                    && row.resolution_strategy.is_some() != row.allocations.is_empty(),
                "inconsistent provider resolution"
            );
            for a in &row.allocations {
                let selected = row
                    .candidates
                    .iter()
                    .find(|c| c.provider_idx == a.provider_idx)
                    .context("allocated provider has no candidate witness")?;
                allocated.push((
                    row.consumer_idx,
                    a.provider_idx,
                    row.flow_id,
                    &row.flow_version,
                    a.weight.to_bits(),
                    selected.eligibility == Eligibility::AcceptedAvoidedBurdenReference,
                ));
            }
        }
        routes.sort_unstable();
        allocated.sort_unstable();
        ensure!(
            routes == allocated,
            "allocation and balance witnesses differ"
        );
    }
    Ok(())
}

fn candidates(ctx: &ContextIndex<'_>, row: &Decision) -> Result<BTreeSet<i32>> {
    let mut pool = BTreeSet::new();
    let mut before_lineage = BTreeSet::new();
    for candidate in &row.candidates {
        if !matches!(
            candidate.eligibility,
            Eligibility::AcceptedOppositeSignReference
                | Eligibility::AcceptedReferenceOutput
                | Eligibility::AcceptedAvoidedBurdenReference
        ) {
            continue;
        }
        let idx = candidate.provider_idx;
        let actual = process(ctx.graph, idx)?;
        let port = ctx
            .ports
            .get(&idx)
            .context("provider lacks an exact reference port")?;
        ensure!(
            candidate.output_exchange_is_reference
                && candidate
                    .output_normalized_amount
                    .is_none_or(|x| x.to_bits() == port.raw_amount.to_bits())
                && candidate.provider_id == actual.process_id
                && candidate.provider_version == actual.process_version
                && candidate.model_id == actual.model_id
                && candidate.model_version == actual.model_version
                && candidate.location == actual.location
                && port.flow_id == row.flow_id
                && port.flow_version == row.flow_version
                && candidate.reference_exchange_internal_id.as_ref()
                    == Some(&port.reference_exchange_internal_id)
                && candidate
                    .reference_coefficient
                    .is_some_and(|x| x.to_bits() == port.coefficient.to_bits())
                && candidate.output_exchange_internal_id
                    == candidate.reference_exchange_internal_id
                && before_lineage.insert(idx),
            "provider decision conflicts with its frozen reference"
        );
        if candidate.lineage_rejection_reason.is_none() {
            pool.insert(idx);
        }
    }
    ensure!(
        usize::try_from(row.candidate_provider_count)? == before_lineage.len(),
        "conflicting provider count before lineage filtering"
    );
    Ok(pool)
}

fn select(
    ctx: &ContextIndex<'_>,
    row: &Decision,
    eligible: &BTreeSet<i32>,
) -> Result<(Selection, Option<Tier>, Vec<i32>)> {
    let consumer = process(ctx.graph, row.consumer_idx)?;
    let strategy = row.resolution_strategy;
    if matches!(
        strategy,
        Some(Strategy::ExplicitProvider | Strategy::SelectedModelResult)
    ) {
        let [one] = row.allocations.as_slice() else {
            anyhow::bail!("ambiguous explicit binding")
        };
        ensure!(
            eligible.contains(&one.provider_idx) && close(one.weight, 1.0),
            "explicit provider is not eligible"
        );
        let source = if strategy == Some(Strategy::ExplicitProvider) {
            Selection::ExplicitProvider
        } else {
            Selection::SelectedModelResult
        };
        return Ok((source, None, vec![one.provider_idx]));
    }
    if eligible.len() == 1 {
        return Ok((
            Selection::SingleProvider,
            None,
            eligible.iter().copied().collect(),
        ));
    }
    let same = eligible
        .iter()
        .copied()
        .filter(|&i| {
            let provider = &ctx.graph.processes[usize::try_from(i).expect("verified candidate")];
            consumer.model_id.is_some()
                && consumer.model_id == provider.model_id
                && consumer.model_version.is_some()
                && consumer.model_version == provider.model_version
        })
        .collect::<BTreeSet<_>>();
    if same.len() == 1 {
        return Ok((Selection::SameModel, None, same.into_iter().collect()));
    }
    let (choice, within) = if same.is_empty() {
        (Selection::Geography, eligible)
    } else {
        (Selection::SameModelGeography, &same)
    };
    let anchor = match row.supply_region_source {
        Some(Anchor::ExchangeLocation) => {
            let value = normalize(row.supply_region_location.as_deref());
            ensure!(
                row.exchange_location_present && value.is_some(),
                "missing exchange supply region"
            );
            value
        }
        Some(Anchor::ConsumerProcessLocation) => {
            let value = normalize(consumer.location.as_deref());
            ensure!(
                value.is_some() && value == normalize(row.supply_region_location.as_deref()),
                "consumer supply region mismatch"
            );
            value
        }
        Some(Anchor::Unspecified) => {
            ensure!(
                row.supply_region_location.is_none()
                    && normalize(consumer.location.as_deref()).is_none(),
                "unexpected supply region"
            );
            None
        }
        None => anyhow::bail!("missing frozen geographic anchor"),
    };
    let mut ranked = Vec::with_capacity(within.len());
    for &i in within {
        let provider = process(ctx.graph, i)?;
        ranked.push((
            i,
            geography(anchor.as_deref(), provider.location.as_deref()),
        ));
    }
    let best = ranked
        .iter()
        .map(|(_, v)| *v)
        .min_by_key(|v| rank(*v))
        .context("empty provider tier")?;
    Ok((
        choice,
        Some(best),
        ranked
            .into_iter()
            .filter_map(|(i, v)| (v == best).then_some(i))
            .collect(),
    ))
}

fn compare_allocation(
    ctx: &ContextIndex<'_>,
    row: &Decision,
    index: usize,
) -> Result<Option<Pool>> {
    let eligible = candidates(ctx, row)?;
    if row.allocations.is_empty() {
        return Ok(None);
    }
    let mut prior = BTreeMap::new();
    for a in &row.allocations {
        ensure!(
            eligible.contains(&a.provider_idx)
                && a.weight.is_finite()
                && a.weight > 0.0
                && prior.insert(a.provider_idx, a.weight).is_none(),
            "invalid recorded provider weight"
        );
    }
    ensure!(
        close(prior.values().sum(), 1.0),
        "recorded weights must sum to one"
    );
    let (choice, geography, tier) = select(ctx, row, &eligible)?;
    let unit = ctx
        .units
        .get(&(row.flow_id, row.flow_version.as_str()))
        .copied()
        .unwrap_or("");
    let selected = tier
        .into_iter()
        .map(|i| {
            (
                i,
                provider_volume::assess(ctx.amounts.get(&i).copied(), unit),
            )
        })
        .collect::<Vec<_>>();
    let diagnostic_split = provider_volume::split(&selected)?;
    let differs_from_frozen = prior.len() != diagnostic_split.weights.len()
        || diagnostic_split
            .weights
            .iter()
            .any(|(i, v)| prior.get(i).is_none_or(|a| !close(*a, *v)));
    Ok(Some(Pool {
        decision_index: index,
        choice,
        geography,
        selected,
        diagnostic_split,
        differs_from_frozen,
    }))
}

pub(super) fn compare(input: &super::Frozen<'_>, data: &ProviderInputs) -> Result<ProviderReport> {
    let mut result = ProviderReport {
        graph_available: false,
        decisions_available: false,
        decisions: 0,
        assessed: 0,
        unresolved: 0,
        incomplete_tiers: 0,
        changed_count: 0,
        pools: Vec::new(),
    };
    let Some(graph) = &input.compiled_graph else {
        ensure!(
            data.units.is_empty() && data.observations.is_empty(),
            "provider evidence requires a compiled graph"
        );
        return Ok(result);
    };
    ensure!(
        graph.processes.len() == usize::try_from(input.payload.process_count)?,
        "compiled graph size mismatch"
    );
    let mut identities = BTreeSet::new();
    for (index, node) in graph.processes.iter().enumerate() {
        validate_version(&node.process_version, "process version")?;
        if let Some(version) = &node.model_version {
            validate_version(version, "model version")?;
        }
        ensure!(
            usize::try_from(node.process_idx)? == index
                && !node.process_id.is_nil()
                && node.model_id.is_none_or(|id| !id.is_nil())
                && identities.insert((node.process_id, &node.process_version)),
            "invalid process axis or duplicate version"
        );
    }
    result.graph_available = true;
    result.decisions = graph.provider_decisions.len();
    result.decisions_available = !graph.provider_decisions.is_empty();
    let ctx = bind(graph, data)?;
    for (index, row) in graph.provider_decisions.iter().enumerate() {
        let Some(pool) = compare_allocation(&ctx, row, index)? else {
            result.unresolved += 1;
            continue;
        };
        result.incomplete_tiers += usize::from(pool.diagnostic_split.equal_fallback);
        result.changed_count += usize::from(pool.differs_from_frozen);
        result.assessed += 1;
        result.pools.push(pool);
    }
    Ok(result)
}
