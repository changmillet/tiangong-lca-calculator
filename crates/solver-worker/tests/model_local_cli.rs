//! Native entrypoint admission is independent of queue/database configuration.
use std::process::Command;

fn command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_model_calculate"));
    command.env_clear();
    command
}

#[test]
fn describe_is_data_free_and_exposes_actual_local_capability() {
    let output = command().arg("--describe").output().expect("describe");
    assert!(output.status.success());
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON");
    assert_eq!(value["profile"], "lca.model-local.v1");
    assert_eq!(value["inputSchema"], "lca.model-input.v1");
    assert_eq!(value["characterization"], "method-defined-sparse");
    assert_eq!(value["limits"]["maxInstances"], 64);
    assert_eq!(value["capabilities"]["batch"], true);
    assert_eq!(value["capabilities"]["indexedCache"], true);
    assert_eq!(value["capabilities"]["preflight"], true);
    assert_eq!(value["capabilities"]["verifyFull"], true);
    assert_eq!(value["capabilities"]["librarySparse"], true);
    assert_eq!(value["capabilities"]["analyzeLocal"], true);
    assert_ne!(value["engineVersion"].as_str().expect("version"), "");
}

#[test]
fn setup_checks_reject_conflicting_modes_and_missing_cache_without_outputs() {
    let directory = tempfile::tempdir().expect("directory");
    for args in [
        vec!["--describe", "--check"],
        vec!["--describe", "--input", "absent"],
        vec!["--describe", "--build-index"],
        vec!["--check", "--input", "absent"],
        vec!["--check"],
        vec!["--check", "--static-cache", "absent-cache"],
        vec!["--verify-full", "--static-cache", "absent-cache"],
        vec!["--build-index"],
        vec!["--build-index", "--static-cache", "absent-cache"],
        vec!["--preflight"],
        vec!["--preflight", "--static-cache", "absent-cache"],
        vec!["--preflight", "--input", "absent"],
        vec![
            "--preflight",
            "--input",
            "absent",
            "--static-cache",
            "absent-cache",
            "--output-dir",
            "run-out",
        ],
        vec!["--preflight", "--check", "--input", "absent"],
        vec!["--preflight", "--describe"],
        vec![
            "--preflight",
            "--batch",
            "absent.json",
            "--static-cache",
            "absent-cache",
        ],
        vec![
            "--preflight",
            "--jobs",
            "2",
            "--input",
            "absent",
            "--static-cache",
            "absent-cache",
        ],
        vec!["--jobs", "2", "--static-cache", "absent-cache"],
        vec![
            "--batch",
            "absent.json",
            "--jobs",
            "0",
            "--static-cache",
            "absent-cache",
        ],
        vec![
            "--batch",
            "absent.json",
            "--jobs",
            "65",
            "--static-cache",
            "absent-cache",
        ],
        vec![
            "--batch",
            "absent.json",
            "--input",
            "absent-input.json",
            "--static-cache",
            "absent-cache",
        ],
    ] {
        let output = command()
            .current_dir(directory.path())
            .args(args)
            .output()
            .expect("check");
        assert!(!output.status.success());
        assert_eq!(output.stdout, Vec::<u8>::new());
        assert_eq!(
            std::fs::read_dir(directory.path()).expect("files").count(),
            0
        );
    }
}

#[test]
fn m3_modes_reject_conflicting_or_missing_arguments() {
    let directory = tempfile::tempdir().expect("directory");
    for args in [
        vec!["--library-compile"],
        vec!["--library-compile", "--input", "absent"],
        vec![
            "--library-compile",
            "--input",
            "absent",
            "--output-dir",
            "out",
            "--static-cache",
            "cache",
        ],
        vec!["--library-compile", "--describe"],
        vec!["--library-compile", "--analyze-local"],
        vec!["--library-export-lci"],
        vec!["--library-export-lci", "--library-dir", "absent"],
        vec![
            "--library-export-lci",
            "--library-dir",
            "absent",
            "--process-id",
            "p1",
        ],
        vec![
            "--library-export-lci",
            "--library-dir",
            "absent",
            "--process-id",
            "p1",
            "--output",
            "out.json",
            "--output-dir",
            "dir",
        ],
        vec![
            "--library-export-lci",
            "--input",
            "absent",
            "--library-dir",
            "lib",
        ],
        vec!["--library-dir", "absent"],
        vec!["--process-id", "p1"],
        vec!["--output", "out.json", "--input", "absent"],
        vec!["--analyze-local"],
        vec!["--analyze-local", "--input", "absent"],
        vec!["--analyze-local", "--static-cache", "absent"],
        vec![
            "--analyze-local",
            "--input",
            "absent",
            "--static-cache",
            "absent",
            "--output-dir",
            "dir",
        ],
        vec!["--analyze-local", "--preflight", "--input", "absent"],
    ] {
        let output = command()
            .current_dir(directory.path())
            .args(args)
            .output()
            .expect("check");
        assert!(!output.status.success());
        assert_eq!(output.stdout, Vec::<u8>::new());
        assert_eq!(
            std::fs::read_dir(directory.path()).expect("files").count(),
            0
        );
    }
}

#[test]
fn batch_rejects_duplicate_and_existing_output_dirs_before_loading_cache() {
    let directory = tempfile::tempdir().expect("directory");
    let existing = directory.path().join("existing-run");
    std::fs::create_dir(&existing).expect("create existing");
    let input = directory.path().join("input.json");
    std::fs::write(&input, "{}").expect("write input");

    let dup_manifest = directory.path().join("dup.json");
    std::fs::write(
        &dup_manifest,
        serde_json::json!({
            "schemaVersion": "lca.model-batch-input.v1",
            "items": [
                {"id": "a", "input": "input.json", "outputDir": "run-1"},
                {"id": "b", "input": "input.json", "outputDir": "./run-1"}
            ]
        })
        .to_string(),
    )
    .expect("write dup");
    let output = command()
        .args([
            "--batch",
            dup_manifest.to_str().expect("path"),
            "--static-cache",
            "absent-cache",
        ])
        .output()
        .expect("run dup");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("local_batch_duplicate_output"));

    let existing_manifest = directory.path().join("existing.json");
    std::fs::write(
        &existing_manifest,
        serde_json::json!({
            "schemaVersion": "lca.model-batch-input.v1",
            "items": [
                {"id": "a", "input": "input.json", "outputDir": "existing-run"}
            ]
        })
        .to_string(),
    )
    .expect("write existing");
    let output = command()
        .args([
            "--batch",
            existing_manifest.to_str().expect("path"),
            "--static-cache",
            "absent-cache",
        ])
        .output()
        .expect("run existing");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("local_output_exists"));

    let nested_manifest = directory.path().join("nested.json");
    std::fs::write(
        &nested_manifest,
        serde_json::json!({
            "schemaVersion": "lca.model-batch-input.v1",
            "items": [
                {"id": "parent", "input": "input.json", "outputDir": "run-parent"},
                {"id": "child", "input": "input.json", "outputDir": "run-parent/child"}
            ]
        })
        .to_string(),
    )
    .expect("write nested");
    let output = command()
        .args([
            "--batch",
            nested_manifest.to_str().expect("path"),
            "--static-cache",
            "absent-cache",
        ])
        .output()
        .expect("run nested");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("local_batch_duplicate_output"));
}

#[test]
fn invalid_run_inputs_fail_before_loading_factor_assets() {
    let output = command()
        .args(["--static-cache", "missing-cache"])
        .output()
        .expect("input");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("local_input_required"));
}

fn cli_upr_fixture() -> serde_json::Value {
    let unit_id = serde_json::json!([
        {"id": "mass", "version": "1"},
        {"id": "kg", "version": "1"}
    ]);
    serde_json::json!({
        "schemaVersion": "lca.library-upr.v1",
        "libraryId": "cli-roundtrip-lib",
        "processes": [
            {
                "id": "proc-a",
                "version": "1",
                "name": "A",
                "location": "CH",
                "referenceFlowId": "flow-a",
                "referenceFlowVersion": "1",
                "referenceDirection": "Output",
                "referenceAmount": 1.0,
                "unit": "kg",
                "unitIdentity": unit_id,
                "technosphereInputs": [{"providerProcessId": "proc-b", "amount": 2.0}],
                "elementaryExchanges": [{
                    "flowId": "co2",
                    "flowVersion": "1",
                    "direction": "Output",
                    "unit": "kg",
                    "unitIdentity": unit_id,
                    "amount": 1.0
                }]
            },
            {
                "id": "proc-b",
                "version": "1",
                "name": "B",
                "location": "GLO",
                "referenceFlowId": "flow-b",
                "referenceFlowVersion": "1",
                "referenceDirection": "Output",
                "referenceAmount": 1.0,
                "unit": "kg",
                "unitIdentity": unit_id,
                "technosphereInputs": [],
                "elementaryExchanges": [{
                    "flowId": "co2",
                    "flowVersion": "1",
                    "direction": "Output",
                    "unit": "kg",
                    "unitIdentity": unit_id,
                    "amount": 3.0
                }]
            }
        ]
    })
}

#[test]
fn library_compile_and_export_lci_cli_roundtrip() {
    let dir = tempfile::tempdir().expect("tempdir");
    let upr_path = dir.path().join("upr.json");
    let compiled_dir = dir.path().join("compiled-lib");
    let lci_path = dir.path().join("proc-a.lci.json");
    std::fs::write(
        &upr_path,
        serde_json::to_vec_pretty(&cli_upr_fixture()).expect("json"),
    )
    .expect("write");

    let compile_out = command()
        .args([
            "--library-compile",
            "--input",
            upr_path.to_str().expect("upr"),
            "--output-dir",
            compiled_dir.to_str().expect("compiled"),
        ])
        .output()
        .expect("compile");
    assert!(
        compile_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&compile_out.stderr)
    );
    let compile_json: serde_json::Value =
        serde_json::from_slice(&compile_out.stdout).expect("compile json");
    assert_eq!(compile_json["status"], "compiled");
    assert_eq!(compile_json["processCount"], 2);
    assert!(compiled_dir.join("matrix.bin").is_file());
    assert!(compiled_dir.join("axes.json").is_file());
    assert!(compiled_dir.join("manifest.json").is_file());

    let export_out = command()
        .args([
            "--library-export-lci",
            "--library-dir",
            compiled_dir.to_str().expect("compiled"),
            "--process-id",
            "proc-a",
            "--output",
            lci_path.to_str().expect("lci"),
        ])
        .output()
        .expect("export");
    assert!(
        export_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&export_out.stderr)
    );
    let export_json: serde_json::Value =
        serde_json::from_slice(&export_out.stdout).expect("export json");
    assert_eq!(export_json["status"], "exported");
    assert_eq!(export_json["nonzeroInventoryCount"], 1);
    let lci: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&lci_path).expect("read lci")).expect("lci json");
    assert_eq!(lci["schemaVersion"], 1);
    assert_eq!(lci["kind"], "lci");
    assert_eq!(lci["complete"], true);
    let co2 = lci["data"]["items"][0]["amount"].as_f64().expect("amount");
    assert!((co2 - 7.0).abs() <= 1e-12, "expected 7.0, got {co2}");
}
