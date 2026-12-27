//! Explicit local input references and caller-allocated production identities.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundFile {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginalMethodMaterial {
    pub query: BoundFile,
    pub manifest: BoundFile,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordIntent {
    pub job_id: Uuid,
    pub worker_job_id: Uuid,
    pub result_id: Uuid,
    pub original_result: BoundFile,
    pub original_result_id: Uuid,
    pub original_worker_job_id: Uuid,
    pub original_job_id: Uuid,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotPlan {
    pub source_snapshot_tag: String,
    pub snapshot_id: Uuid,
    pub input_packet: BoundFile,
    pub original_snapshot: BoundFile,
    pub original_index: BoundFile,
    pub original_release: BoundFile,
    pub source_closure: BoundFile,
    pub calculation_evidence: Option<BoundFile>,
    /// Accepted only when reading older plans. Never retain a file locator.
    #[serde(default, rename = "coverage_gaps", skip_serializing)]
    pub legacy_gap_file: Option<serde::de::IgnoredAny>,
    pub records: BTreeMap<String, RecordIntent>,
    pub original_method_material: BTreeMap<String, OriginalMethodMaterial>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenerationPlan {
    pub schema_version: String,
    pub operation_id: String,
    pub approved_scope_receipt_sha256: String,
    pub approved_original_record_tags: Vec<String>,
    pub object_endpoint: String,
    pub object_bucket: String,
    pub object_prefix: String,
    pub snapshots: Vec<SnapshotPlan>,
}
