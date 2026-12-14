//! Bounded local facts from the pre-trim axis; never an eligibility or routing override.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use super::{
    ParsedExchange, ProcessMeta, ProcessRow, ProviderLineageGate, ProviderRule,
    ReferencePortCandidate,
};
use serde::Serialize;
use solver_worker::{
    compiled_graph::{
        CompiledProviderFailureReason, CompiledProviderGeographyTier,
        CompiledProviderLineageRejectionReason, CompiledProviderLineageRelationship,
        CompiledProviderResolutionStrategy,
    },
    local_reports::{
        LocalReportWriteOutcome, LocalSnapshotReportMode, LocalSnapshotReportPolicy,
        write_optional_local_report_files,
    },
};
use uuid::Uuid;

const EVENT_LIMIT: usize = 64;
const CANDIDATE_LIMIT: usize = 16;
const TEXT_LIMIT: usize = 128;
const BYTE_LIMIT: usize = 512 * 1024;

#[derive(Debug, Clone, Serialize)]
pub(super) struct Identity {
    pub id: Uuid,
    pub version: String,
}
#[derive(Debug, Clone, Serialize)]
pub(super) struct Locator {
    pub pretrim_candidate_index: i32,
    pub identity: Option<Identity>,
    pub selected_axis_index: Option<i32>,
}
#[derive(Debug, Clone, Serialize)]
pub(super) struct Flow {
    pub id: Uuid,
    pub version: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Stage {
    ProcessParseRejected,
    FlowRevisionRejected,
    ProviderDecision,
}
#[derive(Debug, Clone, Serialize)]
pub(super) struct Candidate {
    pub process: Locator,
    pub reference_exchange_internal_id: Option<String>,
    pub sign_eligible: Option<bool>,
    pub lineage_relationships: Vec<CompiledProviderLineageRelationship>,
    pub lineage_rejection: Option<CompiledProviderLineageRejectionReason>,
    pub selected_for_closure: bool,
}
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ExchangeLocatorSpace {
    ParsedProcessExchange,
    CompiledNetTechnosphereExchange,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Event {
    pub stage: Stage,
    pub consumer: Locator,
    pub exchange_internal_id: Option<String>,
    pub exchange_locator_space: Option<ExchangeLocatorSpace>,
    pub flow: Option<Flow>,
    pub parsed_reference_flow: Option<Flow>,
    pub failure_reason: Option<CompiledProviderFailureReason>,
    pub resolution_strategy: Option<CompiledProviderResolutionStrategy>,
    pub geography_tier: Option<CompiledProviderGeographyTier>,
    pub reference_port_count: Option<usize>,
    pub sign_eligible_process_count: Option<usize>,
    pub lineage_accepted_process_count: Option<usize>,
    pub routing_selected_process_count: Option<usize>,
    pub candidate_records_redacted: usize,
    pub candidate_records_omitted: usize,
    pub candidates: Vec<Candidate>,
}
fn priority(stage: Stage, failed: bool) -> u8 {
    match stage {
        Stage::ProviderDecision if failed => 0,
        Stage::ProviderDecision => 1,
        Stage::FlowRevisionRejected => 2,
        Stage::ProcessParseRejected => 3,
    }
}

impl Event {
    fn key(&self) -> (u8, i32, Option<Uuid>, Option<&str>) {
        (
            priority(self.stage, self.failure_reason.is_some()),
            self.consumer.pretrim_candidate_index,
            self.flow.as_ref().map(|f| f.id),
            self.exchange_internal_id.as_deref(),
        )
    }
}
#[derive(Debug, Clone, Serialize)]
pub(super) struct Report {
    pub schema_version: &'static str,
    pub purpose: &'static str,
    pub candidate_index_space: &'static str,
    pub selected_index_space: &'static str,
    pub identity_visibility: &'static str,
    pub provider_rule: &'static str,
    pub closure_parse_profile: &'static str,
    pub candidate_axis_size: usize,
    pub selected_axis_size: usize,
    pub events_observed: usize,
    pub stage_counts: BTreeMap<Stage, usize>,
    pub events_redacted: usize,
    pub events_omitted: usize,
    pub events: Vec<Event>,
}
pub(super) struct Collector<'a> {
    rows: &'a [ProcessRow],
    report: Report,
}

fn text(value: &str) -> Option<String> {
    (!value.is_empty() && value.len() <= TEXT_LIMIT).then(|| value.to_owned())
}
fn flow(exchange: &ParsedExchange) -> Flow {
    Flow {
        id: exchange.flow_id,
        version: (exchange.flow_version != "unknown")
            .then(|| text(&exchange.flow_version))
            .flatten(),
    }
}
fn identity(id: Uuid, version: &str) -> Option<Identity> {
    Some(Identity {
        id,
        version: text(version)?,
    })
}

#[derive(Clone, Copy)]
pub(super) struct Observation<'a> {
    pub exchange: &'a ParsedExchange,
    pub meta: &'a [ProcessMeta],
    pub ports: Option<&'a Vec<ReferencePortCandidate>>,
    pub sign_eligible: Option<&'a [i32]>,
    pub gate: Option<&'a ProviderLineageGate>,
    pub lineage_count: Option<usize>,
    pub selected: &'a [i32],
    pub failure: Option<CompiledProviderFailureReason>,
    pub strategy: Option<CompiledProviderResolutionStrategy>,
    pub geography: Option<CompiledProviderGeographyTier>,
}

impl<'a> Collector<'a> {
    pub fn new(rows: &'a [ProcessRow], rule: ProviderRule) -> Self {
        Self {
            rows,
            report: Report {
                schema_version: "request_root_closure_diagnostics.v1",
                purpose: "local_selection_evidence_not_calculation_or_publication_qualification",
                candidate_index_space: "pretrim_candidate_axis",
                selected_index_space: "selected_process_axis_not_a_materialized_matrix",
                identity_visibility: "public_process_identities_only",
                provider_rule: rule.as_str(),
                closure_parse_profile: "strict_reference_and_allocation",
                candidate_axis_size: rows.len(),
                selected_axis_size: 0,
                events_observed: 0,
                stage_counts: BTreeMap::new(),
                events_redacted: 0,
                events_omitted: 0,
                events: Vec::new(),
            },
        }
    }
    fn visible(&self, idx: i32) -> bool {
        usize::try_from(idx)
            .ok()
            .and_then(|i| self.rows.get(i))
            .is_some_and(|r| {
                r.state_code == solver_worker::NUMERIC_ELIGIBLE_PUBLIC_PROCESS_STATE
                    && !r.version.is_empty()
                    && r.version.len() <= TEXT_LIMIT
            })
    }
    fn bound_meta(&self, idx: i32, meta: &ProcessMeta) -> bool {
        meta.process_idx == idx
            && usize::try_from(idx)
                .ok()
                .and_then(|i| self.rows.get(i))
                .is_some_and(|r| r.id == meta.process_id && r.version == meta.process_version)
    }
    fn note_redacted(&mut self, stage: Stage) {
        self.report.events_observed += 1;
        self.report.events_redacted += 1;
        *self.report.stage_counts.entry(stage).or_default() += 1;
    }
    fn reserve(
        &mut self,
        idx: i32,
        stage: Stage,
        flow: Option<Uuid>,
        exchange: Option<&str>,
        failed: bool,
    ) -> bool {
        self.report.events_observed += 1;
        *self.report.stage_counts.entry(stage).or_default() += 1;
        if !self.visible(idx) {
            self.report.events_redacted += 1;
            return false;
        }
        let key = (
            priority(stage, failed),
            idx,
            flow,
            exchange.filter(|s| !s.is_empty() && s.len() <= TEXT_LIMIT),
        );
        self.report.events.len() < EVENT_LIMIT
            || self.report.events.last().is_some_and(|e| key < e.key())
    }
    fn push(&mut self, event: Event) {
        self.report.events.push(event);
        self.report.events.sort_by(|a, b| a.key().cmp(&b.key()));
        self.report.events.truncate(EVENT_LIMIT);
    }
    pub fn excluded(
        &mut self,
        idx: i32,
        row: &ProcessRow,
        stage: Stage,
        failure: Option<&super::FlowRevisionFailure>,
        declared: Option<&ParsedExchange>,
    ) {
        if !usize::try_from(idx)
            .ok()
            .and_then(|i| self.rows.get(i))
            .is_some_and(|r| r.id == row.id && r.version == row.version)
        {
            self.note_redacted(stage);
            return;
        }
        if !self.reserve(
            idx,
            stage,
            failure.map(|f| f.flow_id),
            failure.and_then(|f| f.internal_id.as_deref()),
            false,
        ) {
            return;
        }
        self.push(Event {
            stage,
            consumer: Locator {
                pretrim_candidate_index: idx,
                identity: identity(row.id, &row.version),
                selected_axis_index: None,
            },
            exchange_internal_id: failure
                .and_then(|f| f.internal_id.as_deref())
                .and_then(text),
            exchange_locator_space: failure.map(|_| ExchangeLocatorSpace::ParsedProcessExchange),
            flow: failure.map(|f| Flow {
                id: f.flow_id,
                version: f.requested_version.as_deref().and_then(text),
            }),
            parsed_reference_flow: declared.map(flow),
            failure_reason: None,
            resolution_strategy: None,
            geography_tier: None,
            reference_port_count: None,
            sign_eligible_process_count: None,
            lineage_accepted_process_count: None,
            routing_selected_process_count: None,
            candidate_records_redacted: 0,
            candidate_records_omitted: 0,
            candidates: Vec::new(),
        });
    }
    pub fn decision(&mut self, o: Observation<'_>) {
        let idx = o.exchange.process_idx;
        let consumer = usize::try_from(idx).ok().and_then(|i| o.meta.get(i));
        if !consumer.is_some_and(|m| self.bound_meta(idx, m)) {
            self.note_redacted(Stage::ProviderDecision);
            return;
        }
        if !self.reserve(
            idx,
            Stage::ProviderDecision,
            Some(o.exchange.flow_id),
            o.exchange.internal_id.as_deref(),
            o.failure.is_some(),
        ) {
            return;
        }

        let mut candidates = Vec::new();
        let mut hidden = 0;
        let mut omitted = 0;
        for p in o.ports.into_iter().flatten() {
            let meta = usize::try_from(p.process_idx)
                .ok()
                .and_then(|i| o.meta.get(i));
            if !self.visible(p.process_idx)
                || !meta.is_some_and(|m| self.bound_meta(p.process_idx, m))
            {
                hidden += 1;
                continue;
            }
            if candidates.len() == CANDIDATE_LIMIT {
                omitted += 1;
                continue;
            }
            candidates.push(Candidate {
                process: Locator {
                    pretrim_candidate_index: p.process_idx,
                    identity: meta.and_then(|m| identity(m.process_id, &m.process_version)),
                    selected_axis_index: None,
                },
                reference_exchange_internal_id: p
                    .reference_exchange_internal_id
                    .as_deref()
                    .and_then(text),
                sign_eligible: o.sign_eligible.map(|v| v.contains(&p.process_idx)),
                lineage_relationships: o
                    .gate
                    .and_then(|g| g.relationships_by_provider.get(&p.process_idx))
                    .map(|x| x.iter().copied().collect())
                    .unwrap_or_default(),
                lineage_rejection: o
                    .gate
                    .and_then(|g| g.rejection_by_provider.get(&p.process_idx))
                    .copied(),
                selected_for_closure: o.selected.contains(&p.process_idx),
            });
        }
        self.push(Event {
            stage: Stage::ProviderDecision,
            consumer: Locator {
                pretrim_candidate_index: idx,
                identity: consumer.and_then(|m| identity(m.process_id, &m.process_version)),
                selected_axis_index: None,
            },
            exchange_internal_id: o.exchange.internal_id.as_deref().and_then(text),
            exchange_locator_space: Some(ExchangeLocatorSpace::CompiledNetTechnosphereExchange),
            flow: Some(flow(o.exchange)),
            parsed_reference_flow: None,
            failure_reason: o.failure,
            resolution_strategy: o.strategy,
            geography_tier: o.geography,
            reference_port_count: Some(o.ports.map_or(0, Vec::len)),
            sign_eligible_process_count: o.sign_eligible.map(<[i32]>::len),
            lineage_accepted_process_count: o.lineage_count,
            routing_selected_process_count: Some(o.selected.len()),
            candidate_records_redacted: hidden,
            candidate_records_omitted: omitted,
            candidates,
        });
    }
    pub fn finish(mut self, selected: &[i32]) -> Report {
        // The caller materializes the axis in ascending pretrim index order.
        // Avoid allocating another index over the entire closure for a bounded sample.
        let position = |idx: i32| {
            selected
                .binary_search(&idx)
                .ok()
                .and_then(|i| i32::try_from(i).ok())
        };
        self.report.selected_axis_size = selected.len();
        for event in &mut self.report.events {
            event.consumer.selected_axis_index = position(event.consumer.pretrim_candidate_index);
            for c in &mut event.candidates {
                c.process.selected_axis_index = position(c.process.pretrim_candidate_index);
            }
        }
        self.report.events_omitted =
            self.report.events_observed - self.report.events_redacted - self.report.events.len();
        self.report
    }
}

#[derive(Serialize)]
struct Envelope<'a> {
    schema_version: &'static str,
    run_id: Uuid,
    requested_snapshot_id: Option<Uuid>,
    diagnostics: &'a Report,
}

pub(super) fn write(
    report: &Report,
    dir: &Path,
    requested_snapshot_id: Option<Uuid>,
    policy: LocalSnapshotReportPolicy,
) -> anyhow::Result<Option<PathBuf>> {
    if policy.mode == LocalSnapshotReportMode::Disabled {
        return Ok(None);
    }
    let run_id = Uuid::new_v4();
    let path = dir.join(format!("request-root-closure-{run_id}.json"));
    let mut bounded = report.clone();
    let bytes = loop {
        let data = serde_json::to_vec_pretty(&Envelope {
            schema_version: "request_root_closure_diagnostic_file.v1",
            run_id,
            requested_snapshot_id,
            diagnostics: &bounded,
        })?;
        if data.len() <= BYTE_LIMIT || bounded.events.is_empty() {
            break data;
        }
        bounded.events.pop();
        bounded.events_omitted += 1;
    };
    let outcome = write_optional_local_report_files(dir, vec![(path.clone(), bytes)], policy)?;
    super::log_local_report_write_outcome("request-root closure diagnostics", &outcome);
    Ok(match outcome {
        LocalReportWriteOutcome::Written { deleted_paths, .. }
            if !deleted_paths.contains(&path) =>
        {
            Some(path)
        }
        LocalReportWriteOutcome::Written { .. } | LocalReportWriteOutcome::Skipped { .. } => None,
    })
}
