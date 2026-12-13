//! Public offline command qualification with a synthetic singular finite universe.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use solver_worker::calculation_evidence::{canonical_json_sha256, sha256_bytes};

fn binary_hash() -> String {
    let mut file = fs::File::open(env!("CARGO_BIN_EXE_snapshot_builder")).unwrap();
    let mut hash = Sha256::new();
    let mut buffer = [0; 8192];
    loop {
        let n = file.read(&mut buffer).unwrap();
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    hex::encode(hash.finalize())
}

fn command(input: &Path, input_hash: &str, output: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_snapshot_builder"))
        .env_clear()
        // Invalid values would fail immediately if the offline path initialized live clients.
        .env("DATABASE_URL", "not-a-database-url")
        .env("CONN", "not-a-database-url")
        .env("S3_ENDPOINT", "not-an-object-store-url")
        // Neither online argument parsing nor source-closure policy may consume these values.
        .env("SNAPSHOT_BUILDER_DB_MAX_CONNECTIONS", "invalid")
        .env("SNAPSHOT_REPORT_MAX_FILES", "invalid")
        .env("SOURCE_CLOSURE_TOTAL_DOCUMENT_BYTES", "1")
        .args(["--provider-impact-input"])
        .arg(input)
        .args([
            "--provider-impact-input-sha256",
            input_hash,
            "--provider-impact-out",
        ])
        .arg(output)
        .args(extra)
        .output()
        .unwrap()
}

#[test]
fn elementary_only_process_keeps_warning_without_a_spurious_percentage_blocker() {
    let temp = tempfile::tempdir().unwrap();
    let request = temp.path().join("input");
    let output = temp.path().join("output");
    let mut input: Value = serde_json::from_str(include_str!(
        "fixtures/provider_impact_v1/singular-template.json"
    ))
    .unwrap();
    input["expected_worker_sha256"] = json!(binary_hash());
    // Keep one reference product. Its only other exchange is elementary.
    let baseline = &mut input["baseline"];
    baseline["effective_processes"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    let docs = baseline["documents"].as_array_mut().unwrap();
    docs.remove(1);
    let elementary = &mut docs[2];
    elementary["document"]["flowDataSet"]["modellingAndValidation"]["LCIMethod"]["typeOfDataSet"] =
        json!("Elementary flow");
    elementary["document_sha256"] = json!(canonical_json_sha256(&elementary["document"]).unwrap());
    input["baseline_sha256"] = json!(canonical_json_sha256(&input["baseline"]).unwrap());
    let bytes = serde_json::to_vec(&input).unwrap();
    fs::write(&request, &bytes).unwrap();
    let result = command(&request, &sha256_bytes(&bytes), &output, &[]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: Value = serde_json::from_slice(&fs::read(output).unwrap()).unwrap();
    for phase in ["before", "after"] {
        let state = &report[phase];
        assert_eq!(state["coverage"]["matching"]["input_edges_total"], 0);
        assert_eq!(state["coverage"]["matching"]["a_write_pct"], 0.0);
        assert_eq!(state["matrix"]["technosphere_entries"], json!([]));
        assert_eq!(
            state["matrix"]["biosphere_entries"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(state["unresolved_balances"], json!([]));
        assert!(
            state["readiness"]["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["code"] == "provider_closure_no_input_edges")
        );
        assert_eq!(state["readiness"]["blockers"], json!([]));
    }
    assert_eq!(report["scope"]["save_admitted"], false);
    assert_eq!(report["scope"]["scientific_qualified"], false);
}

#[test]
fn public_command_is_offline_deterministic_input_bound_and_non_overwriting() {
    let temp = tempfile::tempdir().unwrap();
    let input_path = temp.path().join("request.json");
    let first_path = temp.path().join("first.json");
    let second_path = temp.path().join("second.json");
    let mut input: Value = serde_json::from_str(include_str!(
        "fixtures/provider_impact_v1/singular-template.json"
    ))
    .unwrap();
    // The committed template's baseline/body hashes are independent golden values.
    input["expected_worker_sha256"] = json!(binary_hash());
    let bytes = serde_json::to_vec(&input).unwrap();
    fs::write(&input_path, &bytes).unwrap();
    let input_hash = sha256_bytes(&bytes);
    let first = command(&input_path, &input_hash, &first_path, &[]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let original = fs::read(&first_path).unwrap();
    let mut report: Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(
        report["scope"]["frozen_selection_contract"],
        "worker.provider-impact.frozen-census.v1"
    );
    assert_eq!(report["scope"]["online_census_verified"], false);
    assert_eq!(report["input_sha256"], input_hash);
    assert_eq!(report["operation_counts"]["database_queries"], 0);
    assert_eq!(report["operation_counts"]["factorizations"], 0);
    assert_eq!(report["operation_counts"]["unit_solves"], 0);
    assert_eq!(
        report["before"]["matrix"]["technosphere_entries"],
        json!([
            {"row": 0, "col": 1, "value": 1.0}, {"row": 1, "col": 0, "value": 1.0}
        ])
    );
    let hash = report
        .as_object_mut()
        .unwrap()
        .remove("report_sha256")
        .unwrap();
    assert_eq!(hash, canonical_json_sha256(&report).unwrap());
    assert!(
        command(&input_path, &input_hash, &second_path, &[])
            .status
            .success()
    );
    assert_eq!(original, fs::read(&second_path).unwrap());
    let equals_path = temp.path().join("equals.json");
    let equals = Command::new(env!("CARGO_BIN_EXE_snapshot_builder"))
        .env_clear()
        .env("SNAPSHOT_REPORT_MAX_FILES", "invalid")
        .env("SOURCE_CLOSURE_TOTAL_DOCUMENT_BYTES", "1")
        .args([
            format!("--provider-impact-out={}", equals_path.display()),
            format!("--provider-impact-input-sha256={input_hash}"),
            format!("--provider-impact-input={}", input_path.display()),
        ])
        .output()
        .unwrap();
    assert!(
        equals.status.success(),
        "{}",
        String::from_utf8_lossy(&equals.stderr)
    );
    assert_eq!(original, fs::read(&equals_path).unwrap());
    assert!(
        !command(&input_path, &input_hash, &first_path, &[])
            .status
            .success()
    );
    assert_eq!(original, fs::read(&first_path).unwrap());
    let absent = temp.path().join("must-not-exist.json");
    let conflict = command(&input_path, &input_hash, &absent, &["--process-limit", "1"]);
    assert!(!conflict.status.success());
    assert!(
        String::from_utf8_lossy(&conflict.stderr).contains("unexpected argument '--process-limit'")
    );
    assert!(!command(&input_path, "wrong", &absent, &[]).status.success());
    assert!(!absent.exists());
}

#[test]
fn online_command_retains_its_environment_backed_settings() {
    let result = Command::new(env!("CARGO_BIN_EXE_snapshot_builder"))
        .env_clear()
        .env("SNAPSHOT_REPORT_MAX_FILES", "invalid")
        .arg("--no-lcia")
        .output()
        .unwrap();
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("--snapshot-report-max-files"));
    assert!(stderr.contains("invalid digit"));
}
