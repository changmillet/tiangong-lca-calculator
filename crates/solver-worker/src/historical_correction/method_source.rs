//! Verify original artifact bytes before carrying their method material into a historical result.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use uuid::Uuid;

pub struct OriginalBundleBinding<'a> {
    pub snapshot_id: Uuid,
    pub job_id: Uuid,
    pub snapshot_sha256: &'a str,
    pub process_count: usize,
    pub method_count: usize,
}
/// Constructible only by verifying the separately admitted original byte digests and identities.
#[derive(Debug, Clone)]
pub struct BoundMethodSet {
    value: Value,
    method_count: usize,
}
impl BoundMethodSet {
    #[must_use]
    pub fn method_count(&self) -> usize {
        self.method_count
    }
    pub(crate) fn into_value(self) -> Value {
        self.value
    }
    pub fn from_original(
        query: &[u8],
        query_sha256: &str,
        manifest: &[u8],
        manifest_sha256: &str,
        binding: &OriginalBundleBinding<'_>,
    ) -> Result<Self> {
        ensure!(
            crate::calculation_evidence::sha256_bytes(query) == query_sha256,
            "historical_query_digest"
        );
        ensure!(
            crate::calculation_evidence::sha256_bytes(manifest) == manifest_sha256,
            "historical_manifest_digest"
        );
        let query: Value = serde_json::from_slice(query)?;
        let manifest: Value = serde_json::from_slice(manifest)?;
        ensure!(
            query["format"] == "all-unit-query:v2" && query["version"] == 2,
            "historical_query_format"
        );
        ensure!(
            query["snapshotId"] == binding.snapshot_id.to_string(),
            "historical_query_snapshot"
        );
        ensure!(
            query["calculationBundle"]["manifestSha256"] == manifest_sha256,
            "historical_manifest_reference"
        );
        ensure!(
            manifest["schemaVersion"] == crate::calculation_bundle::CALCULATION_BUNDLE_FORMAT,
            "historical_bundle_schema"
        );
        ensure!(
            manifest["snapshot"]["id"] == binding.snapshot_id.to_string()
                && manifest["snapshot"]["sha256"] == binding.snapshot_sha256,
            "historical_bundle_snapshot"
        );
        ensure!(
            query["jobId"] == binding.job_id.to_string()
                && query["calculationBundle"]["calculationId"] == binding.job_id.to_string()
                && manifest["calculationId"] == binding.job_id.to_string()
                && query["calculationBundle"]["bundleContentHash"] == manifest["bundleContentHash"],
            "historical_original_job_binding"
        );
        ensure!(
            query["processCount"].as_u64() == Some(u64::try_from(binding.process_count)?)
                && query["impactCount"].as_u64() == Some(u64::try_from(binding.method_count)?)
                && manifest["snapshot"]["processCount"] == query["processCount"]
                && manifest["snapshot"]["impactCount"] == query["impactCount"],
            "historical_original_bundle_dimensions"
        );
        let value = manifest
            .get("methodSet")
            .filter(|v| v.is_object())
            .context("historical_method_set")?
            .clone();
        ensure!(
            binding.method_count > 0
                && value["methodCount"].as_u64() == Some(u64::try_from(binding.method_count)?),
            "historical_method_count"
        );
        Ok(Self {
            value,
            method_count: binding.method_count,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (Uuid, Vec<u8>, Vec<u8>) {
        let sid = Uuid::nil();
        let manifest = serde_json::to_vec(&serde_json::json!({"schemaVersion":crate::calculation_bundle::CALCULATION_BUNDLE_FORMAT,"snapshot":{"id":sid,"sha256":"original-snapshot-sha","processCount":2,"impactCount":1},"calculationId":sid,"bundleContentHash":"source-bound-content","methodSet":{"methodCount":1,"bundleVersion":"1.2.4"}})).unwrap();
        let query = serde_json::to_vec(&serde_json::json!({"format":"all-unit-query:v2","version":2,"snapshotId":sid,"jobId":sid,"processCount":2,"impactCount":1,"calculationBundle":{"calculationId":sid,"bundleContentHash":"source-bound-content","manifestSha256":crate::calculation_evidence::sha256_bytes(&manifest)}})).unwrap();
        (sid, query, manifest)
    }
    fn binding(id: Uuid) -> OriginalBundleBinding<'static> {
        OriginalBundleBinding {
            snapshot_id: id,
            job_id: id,
            snapshot_sha256: "original-snapshot-sha",
            process_count: 2,
            method_count: 1,
        }
    }
    fn checked(q: &[u8], m: &[u8], binding: &OriginalBundleBinding<'_>) -> Result<BoundMethodSet> {
        BoundMethodSet::from_original(
            q,
            &crate::calculation_evidence::sha256_bytes(q),
            m,
            &crate::calculation_evidence::sha256_bytes(m),
            binding,
        )
    }
    #[test]
    fn carries_actual_original_version_without_current_default_substitution() {
        let (sid, q, m) = fixture();
        let b = checked(&q, &m, &binding(sid)).unwrap();
        assert_eq!(b.into_value()["bundleVersion"], "1.2.4");
    }
    #[test]
    fn substitutions_and_different_source_identity_are_rejected() {
        let (sid, q, m) = fixture();
        let qsha = crate::calculation_evidence::sha256_bytes(&q);
        let msha = crate::calculation_evidence::sha256_bytes(&m);
        assert!(
            BoundMethodSet::from_original(&q, &"0".repeat(64), &m, &msha, &binding(sid)).is_err()
        );
        assert!(
            BoundMethodSet::from_original(&q, &qsha, &m, &"0".repeat(64), &binding(sid)).is_err()
        );
        let mut b = binding(sid);
        b.snapshot_id = Uuid::new_v4();
        assert!(checked(&q, &m, &b).is_err());
        let mut b = binding(sid);
        b.job_id = Uuid::new_v4();
        assert!(checked(&q, &m, &b).is_err());
        let mut b = binding(sid);
        b.snapshot_sha256 = "shadow-matrix";
        assert!(checked(&q, &m, &b).is_err());
        let mut b = binding(sid);
        b.process_count = 3;
        assert!(checked(&q, &m, &b).is_err());
        let mut b = binding(sid);
        b.method_count = 2;
        assert!(checked(&q, &m, &b).is_err());
        let mut query: Value = serde_json::from_slice(&q).unwrap();
        query.as_object_mut().unwrap().remove("jobId");
        assert!(checked(&serde_json::to_vec(&query).unwrap(), &m, &binding(sid)).is_err());
    }
}
