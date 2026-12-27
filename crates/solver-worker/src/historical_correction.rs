//! Bounded, offline historical LCIA materialization. No queue, credentials, publication or database writes.
mod generate;
mod hdf5_input;
pub mod method_source;
pub mod plan;
pub mod projection;

use anyhow::{Context as _, Result, ensure};
use plan::{BoundFile, GenerationPlan};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};

pub const PLAN_SCHEMA: &str = "lca.historical-result-generation.v1";
const MAX_PLAN_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ARTIFACT_BYTES: u64 = 1024 * 1024 * 1024;

fn is_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn canonical_relative(path: &str) -> bool {
    !path.is_empty()
        && path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}
fn require_endpoint(endpoint: &str) -> Result<()> {
    let host = endpoint
        .strip_prefix("https://")
        .and_then(|s| s.strip_suffix("/storage/v1/s3"))
        .context("historical_fixed_https_endpoint")?;
    ensure!(
        host.len() <= 253
            && host.contains('.')
            && !host.ends_with(".invalid")
            && !host.ends_with(".localhost")
            && host.split('.').all(|label| !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
            && !host.bytes().all(|b| b.is_ascii_digit() || b == b'.'),
        "historical_object_host"
    );
    Ok(())
}
fn require_https_base(base: &str) -> Result<()> {
    let (endpoint, rest) = base
        .split_once("/storage/v1/s3/")
        .context("historical_object_namespace")?;
    require_endpoint(&format!("{endpoint}/storage/v1/s3"))?;
    let relative = rest
        .strip_suffix('/')
        .context("historical_object_base_trailing_slash")?;
    ensure!(canonical_relative(relative), "historical_object_base_path");
    Ok(())
}
fn object_base(plan: &GenerationPlan) -> Result<String> {
    require_endpoint(&plan.object_endpoint)?;
    ensure!(
        !plan.object_bucket.contains('/') && canonical_relative(&plan.object_bucket),
        "historical_object_bucket"
    );
    if !plan.object_prefix.is_empty() {
        safe_relative(&plan.object_prefix)?;
    }
    let suffix = if plan.object_prefix.is_empty() {
        String::new()
    } else {
        format!("{}/", plan.object_prefix)
    };
    let base = format!("{}/{}/{suffix}", plan.object_endpoint, plan.object_bucket);
    require_https_base(&base)?;
    Ok(base)
}
fn safe_relative(path: &str) -> Result<&Path> {
    let p = Path::new(path);
    ensure!(
        canonical_relative(path) && p.components().all(|c| matches!(c, Component::Normal(_))),
        "historical_relative_path"
    );
    Ok(p)
}
fn read_bound(root: &Path, reference: &BoundFile) -> Result<Vec<u8>> {
    ensure!(
        is_digest(&reference.sha256)
            && reference.bytes > 0
            && reference.bytes <= MAX_ARTIFACT_BYTES,
        "historical_file_reference"
    );
    let relative = safe_relative(&reference.path)?;
    let mut path = root.to_path_buf();
    for c in relative.components() {
        path.push(c.as_os_str());
        ensure!(
            !fs::symlink_metadata(&path)?.file_type().is_symlink(),
            "historical_symlink"
        );
    }
    let metadata = fs::metadata(&path)?;
    ensure!(
        metadata.is_file() && metadata.len() == reference.bytes,
        "historical_file_size"
    );
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_ARTIFACT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        u64::try_from(bytes.len())? == reference.bytes
            && crate::calculation_evidence::sha256_bytes(&bytes) == reference.sha256,
        "historical_file_digest"
    );
    Ok(bytes)
}
fn private_directory(path: &Path) -> Result<()> {
    fs::create_dir(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}
fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}
fn canonical(v: &Value) -> Result<Vec<u8>> {
    crate::calculation_evidence::canonical_json_bytes(v)
}

/// The fingerprint is obtained from the actual executable bytes and owned source, never a caller value.
/// The plan digest commits to the admitted historical sources and production-only identities/addresses.
pub fn descriptor(plan_sha256: &str, offline_verification: bool) -> Result<Value> {
    ensure!(is_digest(plan_sha256), "historical_plan_digest");
    let executable = fs::read(std::env::current_exe()?)?;
    Ok(
        json!({"schema":"lca.historical-result-producer.v1","executionStage":if offline_verification{"offline-verification"}else{"production-generation"},"productionIdentityEligible":!offline_verification,"producerVersion":env!("CARGO_PKG_VERSION"),"binarySha256":crate::calculation_evidence::sha256_bytes(&executable),"targetOs":std::env::consts::OS,"targetArch":std::env::consts::ARCH,"baseWorkerFingerprint":crate::calculation_contract::fingerprint(),"baseWorkerDescriptor":serde_json::from_str::<Value>(&crate::calculation_contract::descriptor())?,"producerSourceSha256":crate::calculation_evidence::sha256_bytes(include_bytes!("historical_correction.rs")),"generatorSourceSha256":crate::calculation_evidence::sha256_bytes(include_bytes!("historical_correction/generate.rs")),"projectionSourceSha256":crate::calculation_evidence::sha256_bytes(include_bytes!("historical_correction/projection.rs")),"methodBindingSourceSha256":crate::calculation_evidence::sha256_bytes(include_bytes!("historical_correction/method_source.rs")),"planSha256":plan_sha256,"inputProfile":"frozen-original-technosphere-and-ordered-process-method-axes-and-demand","lciaProfile":"original-method-documents;exact-flow-version-direction;unique-source-nonregional-default","defaultsMaterial":"original-documents-only;compiled-current-DEFAULTS-not-consumed","producerPurpose":"explicit-historical-correction;not-ordinary-snapshot-selection","publication":"local-candidate-only;upload-and-registration-external"}),
    )
}
struct Context<'a> {
    input: &'a Path,
    output: &'a Path,
    base: &'a str,
    fingerprint: String,
}

pub fn validate_plan(
    bytes: &[u8],
    expected_sha256: &str,
    approved_object_base: &str,
) -> Result<GenerationPlan> {
    ensure!(
        u64::try_from(bytes.len())? <= MAX_PLAN_BYTES
            && crate::calculation_evidence::sha256_bytes(bytes) == expected_sha256,
        "historical_plan_digest"
    );
    let plan: GenerationPlan = serde_json::from_slice(bytes)?;
    ensure!(
        plan.schema_version == PLAN_SCHEMA
            && !plan.operation_id.trim().is_empty()
            && is_digest(&plan.approved_scope_receipt_sha256),
        "historical_plan_identity"
    );
    let object_base = object_base(&plan)?;
    ensure!(
        object_base == approved_object_base,
        "historical_object_base_not_approved"
    );
    let allowed: BTreeSet<_> = plan.approved_original_record_tags.iter().collect();
    ensure!(
        !allowed.is_empty()
            && allowed.len() == plan.approved_original_record_tags.len()
            && allowed.iter().all(|s| is_digest(s)),
        "historical_scope_inventory"
    );
    let mut found = BTreeSet::new();
    let mut identities = BTreeSet::new();
    ensure!(!plan.snapshots.is_empty(), "historical_empty_plan");
    for s in &plan.snapshots {
        ensure!(
            is_digest(&s.source_snapshot_tag)
                && !s.snapshot_id.is_nil()
                && identities.insert(s.snapshot_id),
            "historical_snapshot_identity"
        );
        ensure!(!s.records.is_empty(), "historical_no_jobs");
        for (tag, r) in &s.records {
            ensure!(
                allowed.contains(tag) && found.insert(tag),
                "historical_unadmitted_record"
            );
            ensure!(
                r.job_id != r.original_job_id
                    && r.worker_job_id != r.original_worker_job_id
                    && r.result_id != r.original_result_id,
                "historical_original_identity_reuse"
            );
            for id in [r.job_id, r.worker_job_id, r.result_id] {
                ensure!(
                    !id.is_nil() && identities.insert(id),
                    "historical_reused_identity"
                );
            }
        }
    }
    ensure!(found == allowed, "historical_scope_incomplete");
    Ok(plan)
}

/// The authenticated coordinator owns source admission and caller permissions.
/// A byte hash is integrity evidence, never approval or a replacement for that coordinator.
#[allow(clippy::too_many_arguments)]
pub fn produce(
    plan_path: &Path,
    expected_sha256: &str,
    input_root: &Path,
    output_root: &Path,
    approved_object_base: &str,
    validate_only: bool,
    offline_verification: bool,
) -> Result<Value> {
    let metadata = fs::symlink_metadata(plan_path)?;
    ensure!(
        metadata.is_file()
            && !metadata.file_type().is_symlink()
            && metadata.len() <= MAX_PLAN_BYTES,
        "historical_plan_file"
    );
    let plan = validate_plan(&fs::read(plan_path)?, expected_sha256, approved_object_base)?;
    let input: PathBuf = input_root.canonicalize()?;
    ensure!(
        input.is_dir() && !output_root.exists(),
        "historical_directories"
    );
    if validate_only {
        return Ok(
            json!({"status":"plan-validated","records":plan.approved_original_record_tags.len(),"dataArtifactsVerified":false,"publication":false}),
        );
    }
    ensure!(
        offline_verification
            || (std::env::consts::OS == "linux" && std::env::consts::ARCH == "x86_64"),
        "historical_production_target_requires_linux_x86_64"
    );
    let descriptor = descriptor(expected_sha256, offline_verification)?;
    let fingerprint = crate::calculation_evidence::canonical_json_sha256(&descriptor)?;
    private_directory(output_root)?;
    let production_base = object_base(&plan)?;
    let context = Context {
        input: &input,
        output: output_root,
        base: &production_base,
        fingerprint: fingerprint.clone(),
    };
    let mut receipts = Vec::new();
    for snapshot in &plan.snapshots {
        match generate::snapshot(&context, snapshot) {
            Ok(receipt) => receipts.push(receipt),
            Err(error) => {
                let details = format!("{error:#}").chars().take(8192).collect::<String>();
                write_new(
                    &output_root.join("failure.json"),
                    &canonical(
                        &json!({"status":"failed-before-publication","sourceSnapshotTag":snapshot.source_snapshot_tag,"details":details,"registered":false,"uploaded":false}),
                    )?,
                )?;
                return Err(error);
            }
        }
    }
    let receipt = json!({"schema":"lca.historical-result-production.v1","status":if offline_verification{"offline-verification-only"}else{"generated-awaiting-upload-and-registration"},"productionIdentityEligible":!offline_verification,"operationId":plan.operation_id,"scopeReceiptSha256":plan.approved_scope_receipt_sha256,"planSha256":expected_sha256,"descriptor":descriptor,"fingerprint":fingerprint,"snapshots":receipts,"registered":false,"uploaded":false});
    write_new(&output_root.join("receipt.json"), &canonical(&receipt)?)?;
    Ok(
        json!({"status":if offline_verification{"offline-verification-only"}else{"generated-awaiting-upload-and-registration"},"productionIdentityEligible":!offline_verification,"records":plan.approved_original_record_tags.len(),"fingerprint":fingerprint,"registered":false,"uploaded":false}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn example_plan() -> GenerationPlan {
        use plan::{BoundFile, RecordIntent, SnapshotPlan};
        let bound = || BoundFile {
            path: "inputs/source.json".into(),
            sha256: "0".repeat(64),
            bytes: 1,
        };
        let record = RecordIntent {
            job_id: uuid::Uuid::from_u128(2),
            worker_job_id: uuid::Uuid::from_u128(3),
            result_id: uuid::Uuid::from_u128(4),
            original_result_id: uuid::Uuid::from_u128(5),
            original_worker_job_id: uuid::Uuid::from_u128(6),
            original_job_id: uuid::Uuid::from_u128(7),
            original_result: bound(),
        };
        GenerationPlan {
            schema_version: PLAN_SCHEMA.into(),
            operation_id: "synthetic-unit-test".into(),
            approved_scope_receipt_sha256: "1".repeat(64),
            approved_original_record_tags: vec!["2".repeat(64)],
            object_endpoint: "https://objects.example.org/storage/v1/s3".into(),
            object_bucket: "worker-results".into(),
            object_prefix: "scoped-corrections".into(),
            snapshots: vec![SnapshotPlan {
                source_snapshot_tag: "3".repeat(64),
                snapshot_id: uuid::Uuid::from_u128(1),
                input_packet: bound(),
                original_snapshot: bound(),
                original_index: bound(),
                original_release: bound(),
                source_closure: bound(),
                calculation_evidence: None,
                legacy_gap_file: None,
                records: [("2".repeat(64), record)].into(),
                original_method_material: std::collections::BTreeMap::new(),
            }],
        }
    }
    fn validate(value: &GenerationPlan) -> Result<GenerationPlan> {
        let bytes = serde_json::to_vec(value)?;
        validate_plan(
            &bytes,
            &crate::calculation_evidence::sha256_bytes(&bytes),
            "https://objects.example.org/storage/v1/s3/worker-results/scoped-corrections/",
        )
    }
    #[test]
    fn bounded_plan_preserves_explicit_source_identities_and_namespace() {
        let plan = example_plan();
        let checked = validate(&plan).unwrap();
        assert_eq!(checked.approved_original_record_tags.len(), 1);
        assert_eq!(
            object_base(&checked).unwrap(),
            "https://objects.example.org/storage/v1/s3/worker-results/scoped-corrections/"
        );
    }
    #[test]
    fn historical_snapshot_plan_ignores_only_the_legacy_gap_file() {
        let plan = example_plan();
        let expected = serde_json::to_value(&plan).unwrap();
        let mut legacy = expected.clone();
        legacy["snapshots"][0]["coverage_gaps"] = json!({
            "path": "inputs/retired.jsonl", "sha256": "a".repeat(64), "bytes": 42
        });
        let bytes = serde_json::to_vec(&legacy).unwrap();
        let restored = validate_plan(
            &bytes,
            &crate::calculation_evidence::sha256_bytes(&bytes),
            &object_base(&plan).unwrap(),
        )
        .expect("the old file reference does not require a gap file");
        assert_eq!(serde_json::to_value(restored).unwrap(), expected);

        legacy["snapshots"][0]["human_approval"] = json!("APPROVE");
        assert!(serde_json::from_value::<GenerationPlan>(legacy).is_err());
    }
    #[test]
    fn plan_byte_substitution_and_unknown_authority_fields_are_rejected() {
        let plan = example_plan();
        let bytes = serde_json::to_vec(&plan).unwrap();
        assert!(validate_plan(&bytes, &"f".repeat(64), &object_base(&plan).unwrap()).is_err());
        let mut body = serde_json::to_value(&plan).unwrap();
        body["human_approval"] = json!("APPROVE");
        let changed = serde_json::to_vec(&body).unwrap();
        assert!(
            validate_plan(
                &changed,
                &crate::calculation_evidence::sha256_bytes(&changed),
                &object_base(&plan).unwrap()
            )
            .is_err()
        );
    }
    #[test]
    fn unadmitted_missing_duplicate_and_reused_identities_are_rejected() {
        let mut plan = example_plan();
        plan.approved_original_record_tags.push("4".repeat(64));
        assert!(validate(&plan).is_err());
        let mut plan = example_plan();
        plan.approved_original_record_tags.push("2".repeat(64));
        assert!(validate(&plan).is_err());
        let mut plan = example_plan();
        let record = plan.snapshots[0].records.values_mut().next().unwrap();
        record.job_id = record.original_job_id;
        assert!(validate(&plan).is_err());
        let mut plan = example_plan();
        let record = plan.snapshots[0].records.values_mut().next().unwrap();
        record.worker_job_id = record.job_id;
        assert!(validate(&plan).is_err());
        let mut plan = example_plan();
        plan.object_bucket = "other-bucket".into();
        assert!(validate(&plan).is_err());
        let mut plan = example_plan();
        plan.object_prefix = "../outside".into();
        assert!(validate(&plan).is_err());
    }
    #[test]
    fn endpoint_and_bucket_are_exact_canonical_storage_components() {
        for endpoint in [
            "https://objects.example.org/a/storage/v1/s3",
            "https://objects.example.org//storage/v1/s3",
            "https://objects.example.org /storage/v1/s3",
            "https://objects.example.org/storage/v1/s3/",
            "https://objects.example.org/storage/v1/s3?secret=1",
        ] {
            let mut plan = example_plan();
            plan.object_endpoint = endpoint.into();
            assert!(validate(&plan).is_err());
        }
        for bucket in [".", "..", "", "a/b", "a b", "a%2fb"] {
            let mut plan = example_plan();
            plan.object_bucket = bucket.into();
            assert!(validate(&plan).is_err());
        }
        for prefix in ["a/./b", "a//b", "./a", "a/", "a/%2e%2e/b", "a/../b"] {
            let mut plan = example_plan();
            plan.object_prefix = prefix.into();
            assert!(validate(&plan).is_err());
        }
    }
    #[test]
    fn historical_descriptors_do_not_change_the_ordinary_contract() {
        let before = crate::calculation_contract::fingerprint().to_owned();
        let offline = descriptor(&"0".repeat(64), true).unwrap();
        let production = descriptor(&"0".repeat(64), false).unwrap();
        assert_eq!(offline["productionIdentityEligible"], false);
        assert_eq!(production["productionIdentityEligible"], true);
        assert_ne!(offline, production);
        assert_eq!(before, crate::calculation_contract::fingerprint());
        assert_eq!(production["baseWorkerFingerprint"], before);
    }
    #[test]
    fn local_or_credential_urls_and_escaping_paths_are_rejected() {
        for b in [
            "file:///tmp/",
            "http://gateway:8000/objects/",
            "https://user:secret@example.org/x/",
            "https://localhost/x/",
            "https://store.invalid/x/",
            "https://objects.example.org/x/?token=s",
        ] {
            assert!(require_https_base(b).is_err());
        }
        assert!(
            require_https_base("https://objects.example.org/storage/v1/s3/bucket/historical/")
                .is_ok()
        );
        for p in [
            "../secret",
            "/absolute",
            "a/../../b",
            "a\\b",
            "a/./b",
            "a//b",
            "a/",
            "./a",
            "a b",
            "",
        ] {
            assert!(safe_relative(p).is_err());
        }
        assert!(safe_relative("objects/0123.h5").is_ok());
    }
}
