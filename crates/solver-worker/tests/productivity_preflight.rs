//! Coverage for the opt-in, immutable `matrix_readiness` diagnostic.
use std::fs;
use std::process::Command;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use solver_worker::{
    compiled_graph::{CompiledAllocationStats, CompiledMatchingStats, CompiledReferenceStats},
    preflight::{REQUEST, inspect},
};
use uuid::Uuid;

const REV: &str = "01.00.000";

fn id(index: usize) -> Uuid {
    Uuid::from_u128(u128::try_from(index).unwrap() + 1)
}

fn fixture(n: usize, entries: &[(usize, usize, f64)]) -> Value {
    let k = entries.len();
    let edges = entries
        .iter()
        .map(|&(row, col, value)| json!({"row":row,"col":col,"value":value}))
        .collect::<Vec<_>>();
    let processes=(0..n).map(|i|json!({
        "process_idx":i, "process_id":id(i), "process_version":REV, "partition":"public","location":"CN"
    })).collect::<Vec<_>>();
    let balances = entries
        .iter()
        .enumerate()
        .map(|(index, &(row, col, value))| {
            json!({
                "balancing_process_idx":row,"dependent_process_idx":col,
                "residual_exchange_internal_id":format!("in-{index}"),
                "balancing_reference_exchange_internal_id":"out",
                "flow_id":id(row+500),"flow_version":REV,
                "reference_coefficient":1.0,"residual_coefficient":-value,"routing_weight":1.0,
                "activity_requirement":value
            })
        })
        .collect::<Vec<_>>();
    let ports=(0..n).map(|i|json!({
        "process_idx":i,"flow_id":id(i+500),"flow_version":REV,"reference_exchange_internal_id":"out",
        "coefficient":1.0,"raw_direction":"Output","raw_amount":1.0,"signed_raw_coefficient":1.0,
        "source_flow_type":"product"
    })).collect::<Vec<_>>();
    json!({
        "schema_version":"matrix_readiness_input.v2","snapshot_id":id(1000),
        "coverage":{
            "matching":{
                "input_edges_total":k,"matched_unique_provider":k,"matched_multi_provider":0,
                "unmatched_no_provider":0,"unique_provider_match_pct":100.0,"any_provider_match_pct":100.0,
                "a_write_pct":100.0,"residual_edges_total":k,"a_balance_edges_written":k,"a_input_edges_written":k
            },
            "reference":{"process_total":n,"normalized_process_count":n,"missing_reference_count":0,"invalid_reference_count":0},
            "singular_risk":{"risk_level":"low","prefilter_diag_abs_ge_cutoff":0,"postfilter_a_diag_abs_ge_cutoff":0,
                "m_zero_diagonal_count":0,"m_min_abs_diagonal":1.0},
            "matrix_scale":{"process_count":n,"flow_count":1,"impact_count":1,"a_nnz":k,"b_nnz":1,"c_nnz":1,
                "m_nnz_estimated":n+k,"m_sparsity_estimated":0.9}
        },
        "payload":{
            "model_version":id(1000),"process_count":n,"flow_count":1,"impact_count":1,
            "technosphere_entries":edges,
            "biosphere_entries":[{"row":0,"col":0,"value":2.0}],
            "characterization_factors":[{"row":0,"col":0,"value":3.0}]
        },
        "compiled_graph":{
            "processes":processes,"flows":[],"provider_decisions":[],
            "reference_ports":ports,"balance_resolutions":balances,
            "technosphere_edges":[],"biosphere_edges":[],
            "reference_stats":CompiledReferenceStats::default(),
            "allocation_stats":CompiledAllocationStats::default(),
            "matching_stats":CompiledMatchingStats::default()
        }
    })
}

fn bind(source: &Value) -> Value {
    json!({
        "schema_version":REQUEST,"input_sha256":hex::encode(Sha256::digest(serde_json::to_vec(source).unwrap())),
        "model_version":id(1000),"policy":"strict","near_one_tolerance":1e-10,
        "demand":[[0,1.0]],"high_exposure_min_consumers":50
    })
}

fn run(source: &Value, request: &Value) -> anyhow::Result<Value> {
    let out = inspect(&serde_json::to_vec(source)?, &serde_json::to_vec(request)?)?;
    Ok(serde_json::to_value(out)?)
}

#[test]
fn invertible_negative_activities_are_not_proof_of_productivity() {
    let input = fixture(2, &[(0, 1, 1.0), (1, 0, 1.25)]);
    let mut req = bind(&input);
    req["possible_reversals"] = json!([{"balance_index":1,"evidence_sha256":"a".repeat(64)}]);
    let report = run(&input, &req).unwrap();
    let p = &report["preflight"];
    assert_eq!(report["status"], "failed");
    assert_eq!(p["nonproductive_blocks"], 1);
    assert_eq!(p["rejected_operator_rank"], "invertible");
    assert_eq!(p["diagnostic_solve"]["status"], "rejected_operator");
    assert_eq!(p["components"][0]["members"], json!([0, 1]));
    assert_eq!(p["components"][0]["balances"], json!([0, 1]));
    assert_eq!(
        report["balance_evidence"],
        input["compiled_graph"]["balance_resolutions"]
    );
    assert_eq!(p["possible_reversals"], req["possible_reversals"]);
    assert!(
        report["metrics"]["compute_stability"]["factorization_ready"]
            .as_bool()
            .unwrap()
    );
    let singular = fixture(2, &[(0, 1, 1.0), (1, 0, 1.0)]);
    let exact = run(&singular, &bind(&singular)).unwrap();
    assert_eq!(exact["preflight"]["rejected_operator_rank"], "singular");
    assert_eq!(exact["preflight"]["components"][0]["near_one"], true);
    assert_eq!(exact["status"], "failed");
}

#[test]
fn warn_only_does_not_weaken_legacy_blockers_or_claim_a_solution() {
    for (radius, warning, strict) in [
        (0.69, false, false),
        (0.7, true, false),
        (0.75, true, false),
        (0.8, true, true),
        (0.999_999_999_99, true, true),
    ] {
        let input = fixture(1, &[(0, 0, radius)]);
        let mut req = bind(&input);
        let report = run(&input, &req).unwrap();
        let block = &report["preflight"]["components"][0];
        assert_eq!(block["warning"], warning);
        assert_eq!(block["strict_rejection"], strict);
        if strict {
            assert_eq!(report["status"], "failed");
        }
        req["policy"] = json!("warn_only");
        let advisory = run(&input, &req).unwrap();
        assert_eq!(advisory["preflight"]["policy"], "warn_only");
        assert!(
            advisory["blockers"]
                .as_array()
                .unwrap()
                .iter()
                .all(|b| b["code"] != "productivity_not_certified")
        );
        if warning && !strict {
            assert_eq!(advisory["status"], "passed");
        }
    }
    let mut signed = fixture(2, &[(0, 1, -0.5)]);
    let report = run(&signed, &bind(&signed)).unwrap();
    assert_eq!(report["preflight"]["negative_entries"], 1);
    assert_eq!(
        report["preflight"]["diagnostic_solve"]["status"],
        "rejected_operator"
    );
    assert_eq!(report["status"], "failed");
    signed["coverage"]["reference"]["missing_reference_count"] = json!(1);
    let mut req = bind(&signed);
    req["policy"] = json!("warn_only");
    assert_eq!(run(&signed, &req).unwrap()["status"], "failed");
}

fn evidence(i: usize, intrinsic: &str, peer: &str) -> Value {
    json!({"process_idx":i,"process_id":id(i),"process_version":REV,
        "evidence_sha256":"b".repeat(64),"intrinsic":intrinsic,"peer":peer})
}

#[test]
fn protected_infrastructure_keeps_every_link_and_footprint() {
    // 0 = grid adapter, 1 = freight service, 2..=71 = direct consumers.
    let mut entries = (2..=71).map(|i| (1, i, 0.25)).collect::<Vec<_>>();
    entries.extend([(0, 1, 2.0), (0, 71, 0.5)]);
    let source = fixture(72, &entries);
    let mut req = bind(&source);
    req["node_evidence"] = json!([
        evidence(0, "clean", "clean"),
        evidence(1, "clean", "clean"),
        evidence(2, "clean", "finding")
    ]);
    req["demand"] = json!([[71, 1.0]]);
    let first = run(&source, &req).unwrap();
    let result = &first["preflight"]["diagnostic_solve"];
    assert_eq!(result["status"], "verified");
    assert_eq!(result["indicators"][0]["score"], 6.0);
    assert_eq!(result["inventory_nonzero"], 1);
    assert_eq!(result["exposure"][0]["downstream_consumers"], 71);
    assert_eq!(result["exposure"][1]["downstream_consumers"], 70);
    for node in [0, 1] {
        assert_eq!(result["exposure"][node]["triage"], "protected_hub");
    }
    assert_eq!(result["exposure"][2]["triage"], "peer_advisory");
    assert_eq!(result["exposure"][3]["triage"], "unassessed");
    assert_eq!(first["balance_evidence"].as_array().unwrap().len(), 72);
    req["node_evidence"][0]["intrinsic"] = json!("finding");
    let flagged = run(&source, &req).unwrap();
    let adjusted = &flagged["preflight"]["diagnostic_solve"];
    assert_eq!(
        adjusted["exposure"][0]["triage"],
        "prioritize_local_finding"
    );
    assert_eq!(adjusted["indicators"], result["indicators"]);
    assert_eq!(first["balance_evidence"], flagged["balance_evidence"]);
}

#[test]
fn a_frozen_input_or_witness_cannot_be_silently_replaced() {
    let source = fixture(2, &[(0, 1, 2.0)]);
    let mut wrong = source.clone();
    wrong["compiled_graph"]["balance_resolutions"][0]["activity_requirement"] = json!(0.01);
    assert!(run(&wrong, &bind(&source)).is_err());
    assert!(run(&wrong, &bind(&wrong)).is_err());
    let mut req = bind(&source);
    for bad in [
        json!([]),
        json!([[0, -1]]),
        json!([[2, 1]]),
        json!([[1, 1], [1, 2]]),
    ] {
        req["demand"] = bad;
        assert!(run(&source, &req).is_err());
    }
    let mut req = bind(&source);
    req["possible_reversals"] = json!([{"balance_index":1,"evidence_sha256":"b".repeat(64)}]);
    assert!(run(&source, &req).is_err());
    let mut req = bind(&source);
    req["node_evidence"] = json!([evidence(0, "clean", "clean")]);
    req["node_evidence"][0]["process_version"] = json!("01.00.001");
    assert!(run(&source, &req).is_err());
}

#[test]
fn binary_adds_only_requested_diagnostics_and_never_overwrites_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let source = fixture(3, &[(1, 0, 1e9), (2, 1, 1e-22)]);
    let req = bind(&source);
    let input = dir.path().join("input.json");
    let reference = dir.path().join("req.json");
    let output = dir.path().join("out.json");
    fs::write(&input, serde_json::to_vec(&source).unwrap()).unwrap();
    fs::write(&reference, serde_json::to_vec(&req).unwrap()).unwrap();
    let invoke = |extended: bool| {
        let mut bin = Command::new(env!("CARGO_BIN_EXE_matrix_readiness"));
        bin.arg("--input").arg(&input).arg("--out").arg(&output);
        if extended {
            bin.arg("--preflight").arg(&reference);
        }
        bin.output().unwrap()
    };
    assert!(invoke(false).status.success());
    let legacy: Value = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
    assert!(legacy.get("preflight").is_none());
    let old = fs::read(&output).unwrap();
    assert!(!invoke(true).status.success());
    assert_eq!(old, fs::read(&output).unwrap());
    fs::remove_file(&output).unwrap();
    assert!(invoke(true).status.success());
    let enhanced: Value = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
    let diag = &enhanced["preflight"]["diagnostic_solve"];
    assert_eq!(diag["status"], "verified");
    assert!((diag["exposure"][2]["activity"].as_f64().unwrap() - 1e-13).abs() < 1e-25);
    assert_eq!(enhanced["metrics"], legacy["metrics"]);
    assert_eq!(
        fs::read(input).unwrap(),
        serde_json::to_vec(&source).unwrap()
    );
}

fn tier_fixture() -> Value {
    let mut source = fixture(3, &[(1, 0, 0.5), (2, 0, 0.5)]);
    let graph = &mut source["compiled_graph"];
    let mut candidates = Vec::new();
    for i in [1, 2] {
        graph["reference_ports"][i]["flow_id"] = json!(id(501));
        let balance = &mut graph["balance_resolutions"][i - 1];
        balance["flow_id"] = json!(id(501));
        balance["residual_exchange_internal_id"] = json!("demand");
        balance["residual_coefficient"] = json!(-1.0);
        balance["routing_weight"] = json!(0.5);
        candidates.push(json!({
            "provider_idx":i,"provider_id":id(i),"provider_version":REV,"location":"CN",
            "output_exchange_internal_id":"out","output_exchange_is_reference":true,
            "reference_exchange_internal_id":"out","reference_coefficient":1.0,
            "eligibility":"accepted_opposite_sign_reference",
            // A cached prefix is deliberately untrustworthy for annual eligibility.
            "annual_supply_or_production_volume":if i==1 {1.0}else{9999.0}
        }));
    }
    graph["provider_decisions"] = json!([{
        "flow_id":id(501),"flow_version":REV,"consumer_idx":0,"candidate_provider_count":2,
        "matched_provider_count":2,"resolution_strategy":"split_by_process_volume",
        "used_equal_fallback":false,"supply_region_location":"CN","supply_region_source":"consumer_process_location",
        "exchange_location_present":false,"candidates":candidates,
        "allocations":[{"provider_idx":1,"weight":0.5},{"provider_idx":2,"weight":0.5}]
    }]);
    source
}

fn annual_request(input: &Value) -> Value {
    let mut request = bind(input);
    request["provider_inputs"] = json!({
        "units":[{"flow_id":id(501),"flow_version":REV,"reference_unit":"kg","evidence_sha256":"c".repeat(64)}],
        "observations":[
            {"process_idx":1,"process_id":id(1),"process_version":REV,"evidence_sha256":"a".repeat(64),
             "annual_volume":"1 t/year"},
            {"process_idx":2,"process_id":id(2),"process_version":REV,"evidence_sha256":"b".repeat(64),
             "annual_volume":{"amount":500,"unit":"kg","period":"year"}}]
    });
    request
}

#[test]
fn complete_annual_evidence_changes_proposed_shares_only() {
    let source = tier_fixture();
    let req = annual_request(&source);
    let full = run(&source, &req).unwrap();
    let pool = &full["preflight"]["provider_analysis"]["pools"][0];
    assert_eq!(pool["choice"], "geography");
    assert_eq!(pool["geography"], "same_country");
    let weights = &pool["diagnostic_split"]["weights"];
    assert!((weights[0][1].as_f64().unwrap() - 2.0 / 3.0).abs() < 1e-15);
    assert!((weights[1][1].as_f64().unwrap() - 1.0 / 3.0).abs() < 1e-15);
    assert_eq!(pool["differs_from_frozen"], true);
    assert_eq!(
        full["preflight"]["diagnostic_solve"]["exposure"][1]["activity"],
        0.5
    );
    assert_eq!(
        full["balance_evidence"],
        source["compiled_graph"]["balance_resolutions"]
    );
    for bad in [
        json!("1000 kg/year; normalization-only"),
        json!("year 2024, 5000t"),
        json!("8 MJ/year"),
        json!("9999 缺失数据占位值/年"),
        Value::Null,
    ] {
        let mut incomplete = req.clone();
        incomplete["provider_inputs"]["observations"][0]["annual_volume"] = bad;
        let diag = run(&source, &incomplete).unwrap();
        let comparison = &diag["preflight"]["provider_analysis"]["pools"][0];
        assert_eq!(
            comparison["diagnostic_split"]["weights"],
            json!([[1, 0.5], [2, 0.5]])
        );
        assert_eq!(comparison["diagnostic_split"]["equal_fallback"], true);
        assert_eq!(comparison["differs_from_frozen"], false);
        assert_eq!(
            diag["preflight"]["diagnostic_solve"],
            full["preflight"]["diagnostic_solve"]
        );
    }
    for path in [
        "/provider_inputs/units/0/flow_version",
        "/provider_inputs/observations/1/process_version",
    ] {
        let mut stale = req.clone();
        *stale.pointer_mut(path).unwrap() = json!("01.00.001");
        assert!(run(&source, &stale).is_err());
    }
}

#[test]
fn explicit_then_same_model_then_geography_are_unambiguous() {
    let mut input = tier_fixture();
    let graph = &mut input["compiled_graph"];
    graph["processes"][1]["location"] = json!("US");
    graph["provider_decisions"][0]["candidates"][0]["location"] = json!("US");
    graph["provider_decisions"][0]["supply_region_source"] = json!("exchange_location");
    graph["provider_decisions"][0]["supply_region_location"] = json!("US");
    graph["provider_decisions"][0]["exchange_location_present"] = json!(true);
    let report = run(&input, &annual_request(&input)).unwrap();
    let selection = &report["preflight"]["provider_analysis"]["pools"][0];
    assert_eq!(selection["diagnostic_split"]["weights"], json!([[1, 1.0]]));
    let graph = &mut input["compiled_graph"];
    for i in [0, 2] {
        graph["processes"][i]["model_id"] = json!(id(90));
        graph["processes"][i]["model_version"] = json!(REV);
    }
    graph["provider_decisions"][0]["candidates"][1]["model_id"] = json!(id(90));
    graph["provider_decisions"][0]["candidates"][1]["model_version"] = json!(REV);
    let report = run(&input, &annual_request(&input)).unwrap();
    let selection = &report["preflight"]["provider_analysis"]["pools"][0];
    assert_eq!(selection["choice"], "same_model");
    assert_eq!(selection["diagnostic_split"]["weights"], json!([[2, 1.0]]));
    input["compiled_graph"]["provider_decisions"][0]["resolution_strategy"] =
        json!("explicit_provider");
    assert!(run(&input, &annual_request(&input)).is_err());
    input["compiled_graph"]["provider_decisions"][0]["allocations"] =
        json!([{"provider_idx":1,"weight":1.0}]);
    input["compiled_graph"]["provider_decisions"][0]["matched_provider_count"] = json!(1);
    input["payload"]["technosphere_entries"] = json!([{"row":1,"col":0,"value":1.0}]);
    let graph = &mut input["compiled_graph"];
    graph["balance_resolutions"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    graph["balance_resolutions"][0]["routing_weight"] = json!(1.0);
    graph["balance_resolutions"][0]["activity_requirement"] = json!(1.0);
    let result = run(&input, &annual_request(&input)).unwrap();
    let selection = &result["preflight"]["provider_analysis"]["pools"][0];
    assert_eq!(selection["choice"], "explicit_provider");
    assert_eq!(selection["diagnostic_split"]["weights"], json!([[1, 1.0]]));
}

#[test]
fn balance_evidence_requires_exact_ports_and_allocations() {
    for (path, value) in [
        ("/balance_resolutions/0/flow_version", json!("02.00.000")),
        (
            "/balance_resolutions/0/balancing_reference_exchange_internal_id",
            json!("other"),
        ),
        ("/reference_ports/1/flow_id", json!(id(999))),
        ("/reference_ports/1/raw_amount", json!(0.0)),
        ("/reference_ports/1/raw_amount", json!(-1.0)),
        ("/reference_ports/1/raw_direction", json!("Input")),
        ("/reference_ports/1/signed_raw_coefficient", json!(2.0)),
        (
            "/provider_decisions/0/candidates/0/eligibility",
            json!("accepted_avoided_burden_reference"),
        ),
        ("/processes/1/process_version", json!(" ")),
        ("/processes/1/model_version", json!("")),
        (
            "/provider_decisions/0/failure_reason",
            json!("no_provider_candidates"),
        ),
        ("/provider_decisions/0/candidate_provider_count", json!(1)),
        ("/provider_decisions/0/matched_provider_count", json!(1)),
        (
            "/provider_decisions/0/candidates/0/output_exchange_internal_id",
            json!("other"),
        ),
    ] {
        let mut input = tier_fixture();
        let (parent, key) = path.rsplit_once('/').unwrap();
        input["compiled_graph"].pointer_mut(parent).unwrap()[key] = value;
        assert!(run(&input, &bind(&input)).is_err(), "accepted {path}");
    }
    let mut input = tier_fixture();
    let allocations = &mut input["compiled_graph"]["provider_decisions"][0]["allocations"];
    allocations[0]["weight"] = json!(0.25);
    allocations[1]["weight"] = json!(0.75);
    assert!(run(&input, &bind(&input)).is_err());
    let mut input = tier_fixture();
    let ports = input["compiled_graph"]["reference_ports"]
        .as_array_mut()
        .unwrap();
    ports.push(ports[1].clone());
    assert!(run(&input, &bind(&input)).is_err());
}

#[test]
fn sparse_archive_does_not_imply_a_graph_or_coverage() {
    let source = fixture(2, &[(0, 1, 1.0), (1, 0, 1.25)])["payload"].clone();
    let mut req = bind(&source);
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("sparse.json");
    let reference = dir.path().join("req.json");
    fs::write(&input, serde_json::to_vec(&source).unwrap()).unwrap();
    let invoke = |name: &str, request: &Value, extra: &[&str]| {
        fs::write(&reference, serde_json::to_vec(request).unwrap()).unwrap();
        let output = dir.path().join(name);
        let status = Command::new(env!("CARGO_BIN_EXE_matrix_readiness"))
            .arg("--input")
            .arg(&input)
            .arg("--out")
            .arg(&output)
            .arg("--preflight")
            .arg(&reference)
            .arg("--sparse-only")
            .args(extra)
            .output()
            .unwrap()
            .status;
        assert_eq!(status.success(), output.exists());
        status.success()
    };
    assert!(invoke("fresh", &req, &[]));
    let out: Value = serde_json::from_slice(&fs::read(dir.path().join("fresh")).unwrap()).unwrap();
    assert_eq!(out["schema_version"], "matrix_preflight_report.v1");
    assert_eq!(out["productivity_policy_outcome"], "blocked");
    assert_eq!(out["provider_analysis"]["graph_available"], false);
    assert_eq!(out["balance_provenance_complete"], false);
    assert_eq!(out["components"][0]["input_entries"], json!([0, 1]));
    assert!(out.get("status").is_none() && out.get("coverage").is_none());
    assert!(!invoke("override", &req, &["--no-factorization"]));
    req["node_evidence"] = json!([evidence(0, "clean", "clean")]);
    assert!(!invoke("unbound", &req, &[]));
    fs::write(&input, serde_json::to_vec_pretty(&source).unwrap()).unwrap();
    assert!(!invoke("stale", &bind(&source), &[]));
}

#[test]
fn factorization_success_does_not_hide_diagnostic_overflow() {
    let input = fixture(2, &[(1, 0, 0.5)]);
    let mut req = bind(&input);
    req["demand"] = json!([[0, 1e308]]);
    for policy in ["strict", "warn_only"] {
        req["policy"] = json!(policy);
        let out = run(&input, &req).unwrap();
        assert_eq!(
            out["metrics"]["compute_stability"]["factorization_ready"],
            true
        );
        let diag = &out["preflight"]["diagnostic_solve"];
        assert_eq!(diag["status"], "solve_failed");
        assert_eq!(diag["stage"], "inventory");
        assert_eq!(
            out["status"],
            if policy == "strict" {
                "failed"
            } else {
                "passed"
            }
        );
    }
}

#[test]
fn scaled_cycle_checks_the_original_footprint_in_both_directions() {
    let input = fixture(2, &[(1, 0, 1e9), (0, 1, 2.5e-10)]);
    let out = run(&input, &bind(&input)).unwrap();
    let diag = &out["preflight"]["diagnostic_solve"];
    assert_eq!(diag["status"], "verified");
    assert_eq!(diag["scaling_applied"], true);
    assert!((diag["indicators"][0]["score"].as_f64().unwrap() - 8.0).abs() < 1e-13);
    for check in [&diag["forward"], &diag["indicators"][0]["transpose"]] {
        assert_eq!(check["passed"], true);
        assert!(check["max_backward_error"].as_f64().unwrap() <= 1e-13);
    }
    assert_eq!(
        out["balance_evidence"],
        input["compiled_graph"]["balance_resolutions"]
    );
}

#[test]
fn a_nonzero_inventory_or_transpose_term_must_not_vanish_before_triage() {
    for (b, c, rhs, stage) in [
        (1e-200, 1e-200, 1e200, "transpose:0"),
        (1e-200, 1e200, 1e-200, "inventory"),
        (1e-200, 1e-100, 1e-50, "score"),
    ] {
        let mut input = fixture(1, &[]);
        input["payload"]["biosphere_entries"][0]["value"] = json!(b);
        input["payload"]["characterization_factors"][0]["value"] = json!(c);
        let mut req = bind(&input);
        req["demand"] = json!([[0, rhs]]);
        let out = run(&input, &req).unwrap();
        let diag = &out["preflight"]["diagnostic_solve"];
        assert_eq!(diag["status"], "solve_failed");
        assert_eq!(diag["stage"], stage);
        assert_eq!(out["preflight"]["productivity_policy_outcome"], "blocked");
        assert!(diag.get("exposure").is_none());
    }
}

#[test]
fn missing_provider_decisions_cannot_be_reported_as_a_matching_allocation() {
    let mut input = tier_fixture();
    input["compiled_graph"]["provider_decisions"] = json!([]);
    let report = run(&input, &annual_request(&input)).unwrap();
    let p = &report["preflight"];
    assert_eq!(p["balance_provenance_complete"], true);
    assert_eq!(p["provider_analysis"]["decisions_available"], false);
    assert!(
        report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["code"] == "provider_decisions_missing")
    );
    assert_eq!(p["diagnostic_solve"]["status"], "verified");
}
