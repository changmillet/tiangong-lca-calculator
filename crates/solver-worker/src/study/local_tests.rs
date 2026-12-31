use super::*;
use crate::study::local::{self, ModelInput};

fn local_input(source: SourceInput) -> ModelInput {
    let mut documents = source.documents.into_iter();
    let mut model = Value::Null;
    let mut datasets = vec![];
    for doc in documents.by_ref() {
        let value = serde_json::from_str(&doc.json).unwrap();
        if doc.kind == "lifecyclemodel" {
            model = value;
        } else {
            datasets.push(value);
        }
    }
    ModelInput {
        schema_version: "lca.model-input.v1".into(),
        model,
        datasets,
        backgrounds: vec![],
        methods: source.method_refs,
        amount: 1.0,
        cutoffs: vec![],
        limits: local::LocalLimits::default(),
    }
}
fn background_inventory() -> Value {
    let unit = json!({"flowPropertyId":"mass","flowPropertyVersion":"1","unitGroupId":"kg","unitGroupVersion":"1","internalId":"0","name":"kg"});
    let key = json!({"flowId":"emission","flowVersion":"1","direction":"Output","unit":unit});
    json!({"schemaVersion":1,"source":{"id":"bg","version":"1"},"kind":"lci","complete":true,
        "result":{"uuid":"result","version":"1"},
        "publication":{"publicationId":"provenance-only"},
        "data":{"result":{"uuid":"result","version":"1","quantitativeReference":{"flowId":"feed","flowVersion":"1","direction":"Output","unit":unit,"value":2.0,"amountField":"resultingAmount"}},
        "items":[{"key":key,"amount":6.0}],"nonzeroCount":1}})
}
fn foreground_background() -> ModelInput {
    let source = input(
        vec![
            process(
                "fg",
                vec![
                    raw_exchange("p", "product", "Output", 1.0),
                    raw_exchange("i", "feed", "Input", 2.0),
                    raw_exchange("e", "emission", "Output", 1.0),
                ],
            ),
            process(
                "bg",
                vec![
                    raw_exchange("p", "feed", "Output", 1.0),
                    raw_exchange("original", "emission", "Output", 999.0),
                ],
            ),
        ],
        model(json!([
            instance("a", "fg", json!([])),
            instance("b", "bg", json!([connection("feed", "a")]))
        ])),
        &["product", "feed", "emission"],
    );
    let mut local = local_input(source);
    local.backgrounds.push(background_inventory());
    local
}
fn compile(input: &ModelInput) -> anyhow::Result<PreparedInput> {
    local::prepare(&serde_json::to_vec(input)?, input, &methods())
}
#[test]
fn local_background_reuses_core_without_double_expansion_or_study_binding() {
    let input = foreground_background();
    let prepared = compile(&input).unwrap();
    assert_eq!(prepared.profile_id, local::PROFILE);
    assert!(prepared.study_binding.is_none());
    assert_eq!(prepared.model.source_documents.len(), 0);
    let result = local::execute(&prepared).unwrap();
    assert_eq!(result.g, vec![7.0]);
    assert_eq!(result.h, vec![14.0]);
    assert!(execute(&prepared).is_err());
    let bytes = artifact_bytes(&prepared).unwrap();
    assert!(decode_prepared(&bytes, &sha256(&bytes), &Bounds::default()).is_err());
    let mut doubled = input;
    doubled.amount = 2.0;
    assert_eq!(
        local::execute(&compile(&doubled).unwrap()).unwrap().g,
        vec![14.0]
    );
}
#[test]
fn local_snapshots_remain_editable_and_resource_budgets_can_exceed_study_defaults() {
    let mut input = local_input(single());
    input.amount = 3.0;
    input.limits.max_instances = 128;
    input.limits.max_views = 256;
    assert_eq!(
        local::execute(&compile(&input).unwrap()).unwrap().h,
        vec![30.0]
    );
    input.datasets[0]["processDataSet"]["exchanges"]["exchange"][1]["resultingAmount"] =
        json!(20.0);
    assert_eq!(
        local::execute(&compile(&input).unwrap()).unwrap().h,
        vec![60.0]
    );
    input.limits.max_memory_bytes = 1;
    assert!(compile(&input).is_err());
    input.limits.max_memory_bytes = 0;
    assert!(input.limits.bounds().is_err());
}
#[test]
fn local_inventory_rejects_incomplete_duplicate_or_ambiguous_data_and_missing_connections() {
    for change in 0..7 {
        let mut input = foreground_background();
        match change {
            0 => input.backgrounds[0]["complete"] = json!(false),
            1 => input.backgrounds[0]["data"]["nonzeroCount"] = json!(2),
            2 => {
                input.backgrounds[0]["data"]["result"]["quantitativeReference"]["value"] = json!(0);
            }
            3 => input.backgrounds[0]["data"]["result"]["uuid"] = json!("wrong"),
            4 => input.backgrounds.push(input.backgrounds[0].clone()),
            5 => {
                input.model["lifeCycleModelDataSet"]["lifeCycleModelInformation"]["technology"]["processes"]
                    ["processInstance"][1]["connections"]["outputExchange"] = json!([]);
            }
            _ => input.amount = f64::NAN,
        }
        assert!(compile(&input).is_err(), "case {change}");
    }
    let mut input = foreground_background();
    input.backgrounds[0]["data"]["items"][0]["amount"] = json!(-6.0);
    assert_eq!(
        local::execute(&compile(&input).unwrap()).unwrap().g,
        vec![-5.0]
    );
}

#[test]
fn complete_empty_inventory_is_zero_without_inventing_a_flow_axis() {
    let mut input = foreground_background();
    input.backgrounds[0]["data"]["items"] = json!([]);
    input.backgrounds[0]["data"]["nonzeroCount"] = json!(0);
    input.datasets[0]["processDataSet"]["exchanges"]["exchange"]
        .as_array_mut()
        .unwrap()
        .pop();
    let prepared = compile(&input).unwrap();
    assert_eq!(prepared.numeric.inventory_axes.len(), 0);
    let result = local::execute(&prepared).unwrap();
    assert_eq!(result.g.len(), 0);
    assert_eq!(result.h, vec![0.0]);
    assert!(result.complete_lcia_scores);
    input.backgrounds[0]["complete"] = json!(false);
    assert!(compile(&input).is_err());
}

#[test]
fn background_and_foreground_cannot_merge_incompatible_units_on_one_flow_axis() {
    let mut input = foreground_background();
    input.backgrounds[0]["data"]["items"][0]["key"]["unit"]["name"] = json!("g");
    assert!(
        compile(&input)
            .unwrap_err()
            .to_string()
            .contains("inventory_unit_mismatch")
    );
}

#[test]
fn multiple_explicit_background_instances_scale_independently() {
    let mut input = foreground_background();
    input.datasets[0]["processDataSet"]["exchanges"]["exchange"]
        .as_array_mut()
        .unwrap()
        .push(raw_exchange("j", "feed", "Input", 3.0));
    let instances = input.model["lifeCycleModelDataSet"]["lifeCycleModelInformation"]["technology"]
        ["processes"]["processInstance"]
        .as_array_mut()
        .unwrap();
    instances[1]["connections"]["outputExchange"][0]["downstreamProcess"]["@exchangeId"] =
        json!("i");
    let mut another = instance("c", "bg", json!([connection("feed", "a")]));
    another["connections"]["outputExchange"][0]["downstreamProcess"]["@exchangeId"] = json!("j");
    instances.push(another);
    assert_eq!(
        local::execute(&compile(&input).unwrap()).unwrap().g,
        vec![16.0]
    );
}

#[test]
fn local_instance_budget_can_run_beyond_the_hosted_default() {
    let mut input = foreground_background();
    let instances = input.model["lifeCycleModelDataSet"]["lifeCycleModelInformation"]["technology"]
        ["processes"]["processInstance"]
        .as_array_mut()
        .unwrap();
    for i in 0..64 {
        instances.push(instance(&format!("extra{i}"), "bg", json!([])));
    }
    assert!(compile(&input).is_err());
    input.limits.max_instances = 128;
    let prepared = compile(&input).unwrap();
    assert_eq!(prepared.model.instances.len(), 66);
    assert_eq!(local::execute(&prepared).unwrap().g, vec![7.0]);
}

#[test]
fn method_specific_absence_is_normal_and_does_not_make_local_scores_incomplete() {
    let input = foreground_background();
    let mut selected = methods();
    selected.factors[0].clear();
    let prepared = local::prepare(&serde_json::to_vec(&input).unwrap(), &input, &selected).unwrap();
    assert_eq!(prepared.coverage.len(), 0);
    let result = local::execute(&prepared).unwrap();
    assert_eq!(result.g, vec![7.0]);
    assert_eq!(result.h, vec![0.0]);
    assert!(result.complete_lcia_scores);
    assert_eq!(result.method_mapping_evidence.len(), 1);
    let ev = &result.method_mapping_evidence[0];
    assert_eq!(ev.method_id, "method");
    assert_eq!(ev.method_version, "1");
    assert_eq!(ev.characterized_flow_count, 0);
    assert_eq!(ev.explicit_zero_flow_count, 0);
    assert_eq!(ev.unmatched_flow_count, 1);
    assert_eq!(
        ev.unmatched_flows,
        vec![UnmatchedElementaryFlow {
            flow_id: "emission".into(),
            flow_version: "1".into(),
            direction: "Output".into(),
            amount: 7.0,
        }]
    );
}

#[test]
fn local_method_mapping_evidence_distinguishes_characterized_explicit_zero_and_unmatched_flows() {
    let input = foreground_background();
    let bytes = serde_json::to_vec(&input).unwrap();

    // (a) Normal non-zero factor: characterized_flow_count == 1, zero explicit_zero/unmatched.
    let normal_prepared = local::prepare(&bytes, &input, &methods()).unwrap();
    let normal_result = local::execute(&normal_prepared).unwrap();
    assert_eq!(normal_result.g, vec![7.0]);
    assert_eq!(normal_result.h, vec![14.0]);
    assert_eq!(normal_result.method_mapping_evidence.len(), 1);
    assert_eq!(
        normal_result.method_mapping_evidence[0].characterized_flow_count,
        1
    );
    assert_eq!(
        normal_result.method_mapping_evidence[0].explicit_zero_flow_count,
        0
    );
    assert_eq!(
        normal_result.method_mapping_evidence[0].unmatched_flow_count,
        0
    );
    assert_eq!(
        normal_result.method_mapping_evidence[0]
            .unmatched_flows
            .len(),
        0
    );

    // (b) Explicit 0.0 factor: explicit_zero_flow_count == 1, unmatched_flow_count == 0.
    let mut explicit_zero = methods();
    explicit_zero.factors[0][0].value = 0.0;
    let zero_prepared = local::prepare(&bytes, &input, &explicit_zero).unwrap();
    let zero_result = local::execute(&zero_prepared).unwrap();
    assert_eq!(zero_result.g, vec![7.0]);
    assert_eq!(zero_result.h, vec![0.0]);
    assert!(zero_result.complete_lcia_scores);
    let zero_ev = &zero_result.method_mapping_evidence[0];
    assert_eq!(zero_ev.characterized_flow_count, 0);
    assert_eq!(zero_ev.explicit_zero_flow_count, 1);
    assert_eq!(zero_ev.unmatched_flow_count, 0);
    assert_eq!(zero_ev.unmatched_flows.len(), 0);

    // (c) Verify camelCase JSON serialization on StudyResult and zero-inventory exclusion.
    let mut absent = methods();
    absent.factors[0].clear();
    let absent_prepared = local::prepare(&bytes, &input, &absent).unwrap();
    let absent_result = local::execute(&absent_prepared).unwrap();
    let serialized = serde_json::to_value(&absent_result).unwrap();
    let ev_json = &serialized["methodMappingEvidence"][0];
    assert_eq!(ev_json["methodId"], "method");
    assert_eq!(ev_json["methodVersion"], "1");
    assert_eq!(ev_json["characterizedFlowCount"], 0);
    assert_eq!(ev_json["explicitZeroFlowCount"], 0);
    assert_eq!(ev_json["unmatchedFlowCount"], 1);
    assert_eq!(ev_json["unmatchedFlows"][0]["flowId"], "emission");
    assert_eq!(ev_json["unmatchedFlows"][0]["flowVersion"], "1");
    assert_eq!(ev_json["unmatchedFlows"][0]["direction"], "Output");
    assert_eq!(ev_json["unmatchedFlows"][0]["amount"], 7.0);
    // Without a verified complete static catalog (fail-closed), canonical-vs-foreign split fields
    // are omitted so callers never confuse missing catalog provenance with foreign flows.
    assert!(ev_json.get("notApplicableCanonicalFlowCount").is_none());
    assert!(ev_json.get("unmappedForeignFlowCount").is_none());
    assert!(ev_json.get("unmappedForeignFlows").is_none());

    // Zero-amount inventory flows are excluded from mapping counts and unmatchedFlows.
    let mut zero_inventory = foreground_background();
    zero_inventory.backgrounds[0]["data"]["items"][0]["amount"] = json!(-2.0);
    // fg emits 1.0 + 2 * (-2.0 / 2.0) = -1.0 -> set fg direct emission to 2.0 so net g == 0.0.
    zero_inventory.datasets[0]["processDataSet"]["exchanges"]["exchange"][2]["resultingAmount"] =
        json!(2.0);
    let zi_bytes = serde_json::to_vec(&zero_inventory).unwrap();
    let zi_prepared = local::prepare(&zi_bytes, &zero_inventory, &absent).unwrap();
    let zi_result = local::execute(&zi_prepared).unwrap();
    assert_eq!(zi_result.g, vec![0.0]);
    assert_eq!(zi_result.method_mapping_evidence[0].unmatched_flow_count, 0);
    assert_eq!(
        zi_result.method_mapping_evidence[0].unmatched_flows.len(),
        0
    );

    // (d) Hosted Study results omit methodMappingEvidence entirely (byte-compatible).
    let hosted_prepared = prepare(
        &serde_json::to_vec(&single()).unwrap(),
        &methods(),
        &Bounds::default(),
    )
    .unwrap();
    let hosted_result = execute(&hosted_prepared).unwrap();
    assert_eq!(hosted_result.method_mapping_evidence.len(), 0);
    assert!(
        serde_json::to_value(&hosted_result)
            .unwrap()
            .get("methodMappingEvidence")
            .is_none()
    );
}

#[test]
fn local_method_mapping_evidence_splits_canonical_not_applicable_and_unmapped_foreign_flows() {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    let input = foreground_background();
    let bytes = serde_json::to_vec(&input).unwrap();
    let mut with_catalog = methods();
    with_catalog.factors[0].clear();
    with_catalog.canonical_catalog_flows = Some(Arc::new(BTreeSet::from([(
        DatasetRef {
            id: "emission".into(),
            version: "1".into(),
        },
        "Output".into(),
    )])));

    let catalog_prepared = local::prepare(&bytes, &input, &with_catalog).unwrap();
    assert!(catalog_prepared.canonical_catalog_verified);
    assert_eq!(catalog_prepared.canonical_catalog_columns, vec![0]);
    let catalog_result = local::execute(&catalog_prepared).unwrap();
    let catalog_ev = &catalog_result.method_mapping_evidence[0];
    assert_eq!(catalog_ev.characterized_flow_count, 0);
    assert_eq!(catalog_ev.explicit_zero_flow_count, 0);
    assert_eq!(catalog_ev.unmatched_flow_count, 1);
    assert_eq!(catalog_ev.not_applicable_canonical_flow_count, Some(1));
    assert_eq!(catalog_ev.unmapped_foreign_flow_count, Some(0));
    assert_eq!(catalog_ev.unmapped_foreign_flows.as_deref(), Some(&[][..]));

    // Verified complete catalog with zero matching inventory flows still emits an explicit
    // canonical split (0 canonical not-applicable, 1 unmapped foreign) rather than omitting it.
    let mut verified_empty_match = methods();
    verified_empty_match.factors[0].clear();
    verified_empty_match.canonical_catalog_flows = Some(Arc::new(BTreeSet::from([
        (
            DatasetRef {
                id: "emission".into(),
                version: "2".into(), // wrong version
            },
            "Output".into(),
        ),
        (
            DatasetRef {
                id: "emission".into(),
                version: "1".into(),
            },
            "Input".into(), // opposite direction
        ),
    ])));
    let mismatch_prepared = local::prepare(&bytes, &input, &verified_empty_match).unwrap();
    assert!(mismatch_prepared.canonical_catalog_verified);
    assert_eq!(
        mismatch_prepared.canonical_catalog_columns,
        Vec::<usize>::new()
    );
    let mismatch_result = local::execute(&mismatch_prepared).unwrap();
    let mismatch_ev = &mismatch_result.method_mapping_evidence[0];
    assert_eq!(mismatch_ev.not_applicable_canonical_flow_count, Some(0));
    assert_eq!(mismatch_ev.unmapped_foreign_flow_count, Some(1));
    assert_eq!(
        mismatch_ev.unmapped_foreign_flows.as_ref().unwrap()[0].flow_id,
        "emission"
    );
}

fn static_bundle_two_method_fixture() -> (
    crate::static_lcia_cache::VerifiedStaticLciaBundle,
    crate::static_lcia_cache::VerifiedStaticLciaBundle,
    ModelInput,
) {
    use crate::{
        calculation_evidence::{
            LcaMethodFactorSourceSnapshot, RELEASE_BUNDLE_MANIFEST_SHA256,
            RELEASE_FACTOR_MANIFEST_SHA256,
        },
        static_lcia_cache::{
            StaticLciaDirection, StaticLciaFactor, StaticLciaMethod, VerifiedStaticLciaBundle,
        },
    };
    use std::collections::BTreeMap;
    use uuid::Uuid;

    // Two real pinned release method identities with 0 regional alternatives in lcia_nonregional_defaults.json:
    // method 1 has factor_count = 6, method 2 has factor_count = 12.
    let method_1 = Uuid::parse_str("b2ad6110-c78d-11e6-9d9d-cec0c932ce01").unwrap();
    let method_2 = Uuid::parse_str("14af9ca7-aa1d-4832-b1d9-ab05a06dcb12").unwrap();
    let flow_char = Uuid::parse_str("10000000-0000-4000-8000-000000000001").unwrap();
    let flow_zero = Uuid::parse_str("10000000-0000-4000-8000-000000000002").unwrap();
    let flow_other = Uuid::parse_str("20000000-0000-4000-8000-000000000001").unwrap();
    let flow_foreign = Uuid::parse_str("30000000-0000-4000-8000-000000000001").unwrap();
    let mk_factor = |flow_id, value| StaticLciaFactor {
        flow_id,
        flow_version: "03.00.004".into(),
        direction: StaticLciaDirection::Output,
        value,
    };
    let mut method_1_factors = vec![mk_factor(flow_char, 4.5), mk_factor(flow_zero, 0.0)];
    method_1_factors.extend((3..=6u128).map(|i| {
        mk_factor(
            Uuid::from_u128(0x1000_0000_0000_4000_8000_0000_0000_0000 + i),
            1.0,
        )
    }));
    let mut method_2_factors = vec![mk_factor(flow_other, 9.0)];
    method_2_factors.extend((2..=12u128).map(|i| {
        mk_factor(
            Uuid::from_u128(0x2000_0000_0000_4000_8000_0000_0000_0000 + i),
            1.0,
        )
    }));
    let source_evidence = LcaMethodFactorSourceSnapshot {
        schema_version: "lca.method-factor-source.v1".into(),
        source_kind: "static_cache_bundle".into(),
        bundle_manifest_path: "lciamethods/cache_manifest.json".into(),
        bundle_manifest_sha256: RELEASE_BUNDLE_MANIFEST_SHA256.into(),
        bundle_version: "test".into(),
        source_snapshot_sha256: "a".repeat(64),
        method_manifest_sha256: "b".repeat(64),
        factor_manifest_sha256: RELEASE_FACTOR_MANIFEST_SHA256.into(),
        method_identity_manifest_sha256: "c".repeat(64),
        method_count: 2,
    };
    let mk_method = |method_id, version: &str, name: &str| StaticLciaMethod {
        method_id,
        method_version: version.into(),
        artifact_locator_id: method_id,
        artifact_filename: format!("{name}.json"),
        name: name.into(),
        unit: "unit".into(),
    };
    let declared_methods = vec![
        mk_method(method_1, "01.00.010", "Method 1"),
        mk_method(method_2, "01.00.000", "Method 2"),
    ];
    let complete_bundle = VerifiedStaticLciaBundle::from_test_parts(
        source_evidence.clone(),
        declared_methods.clone(),
        BTreeMap::from([
            (method_1, method_1_factors.clone()),
            (method_2, method_2_factors),
        ]),
        true,
    );
    let partial_bundle = VerifiedStaticLciaBundle::from_test_parts(
        source_evidence,
        declared_methods,
        BTreeMap::from([(method_1, method_1_factors)]),
        false,
    );
    let model_input =
        build_static_bundle_test_model(method_1, flow_char, flow_zero, flow_other, flow_foreign);
    (complete_bundle, partial_bundle, model_input)
}

fn build_static_bundle_test_model(
    method_1: uuid::Uuid,
    flow_char: uuid::Uuid,
    flow_zero: uuid::Uuid,
    flow_other_method: uuid::Uuid,
    flow_foreign: uuid::Uuid,
) -> ModelInput {
    let flow_doc = |id: &str, ver: &str, kind: &str| {
        json!({
            "flowDataSet": {
                "flowInformation": {
                    "dataSetInformation": {"common:UUID": id},
                    "quantitativeReference": {"referenceToReferenceFlowProperty": "0"}
                },
                "administrativeInformation": {
                    "publicationAndOwnership": {"common:dataSetVersion": ver}
                },
                "flowProperties": {
                    "flowProperty": {
                        "@dataSetInternalID": "0",
                        "meanValue": "1",
                        "referenceToFlowPropertyDataSet": {"@refObjectId": "mass", "@version": "1"}
                    }
                },
                "modellingAndValidation": {"LCIMethod": {"typeOfDataSet": kind}}
            }
        })
    };
    let ex = |eid: &str, fid: &str, fver: &str, dir: &str, amt: f64| {
        json!({
            "@dataSetInternalID": eid,
            "referenceToFlowDataSet": {"@refObjectId": fid, "@version": fver},
            "exchangeDirection": dir,
            "resultingAmount": amt
        })
    };
    let proc = json!({
        "processDataSet": {
            "processInformation": {
                "dataSetInformation": {"common:UUID": "p"},
                "quantitativeReference": {"referenceToReferenceFlow": "ref"}
            },
            "administrativeInformation": {
                "publicationAndOwnership": {"common:dataSetVersion": "1"}
            },
            "exchanges": {
                "exchange": [
                    ex("ref", "prod", "1", "Output", 1.0),
                    ex("e1", &flow_char.to_string(), "03.00.004", "Output", 2.0),
                    ex("e2", &flow_zero.to_string(), "03.00.004", "Output", 3.0),
                    ex("e3", &flow_other_method.to_string(), "03.00.004", "Output", 4.0),
                    ex("e4", &flow_other_method.to_string(), "99.00.000", "Output", 5.0),
                    ex("e5", &flow_other_method.to_string(), "03.00.004", "Input", 6.0),
                    ex("e6", &flow_foreign.to_string(), "00.00.001", "Output", 7.0)
                ]
            }
        }
    });
    let model_doc = json!({"lifeCycleModelDataSet":{"lifeCycleModelInformation":{"dataSetInformation":{"common:UUID":"m"},"quantitativeReference":{"referenceToReferenceProcess":"a"},"technology":{"processes":{"processInstance":[{"@dataSetInternalID":"a","referenceToProcess":{"@refObjectId":"p","@version":"1"}}]}}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}}}});
    let fp_doc = json!({"flowPropertyDataSet":{"flowPropertiesInformation":{"dataSetInformation":{"common:UUID":"mass"},"quantitativeReference":{"referenceToReferenceUnitGroup":{"@refObjectId":"kg","@version":"1"}}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}}}});
    let ug_doc = json!({"unitGroupDataSet":{"unitGroupInformation":{"dataSetInformation":{"common:UUID":"kg"},"quantitativeReference":{"referenceToReferenceUnit":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"units":{"unit":{"@dataSetInternalID":"0","name":"kg","meanValue":"1"}}}});
    ModelInput {
        schema_version: "lca.model-input.v1".into(),
        model: model_doc,
        datasets: vec![
            proc,
            flow_doc("prod", "1", "Product flow"),
            flow_doc(&flow_char.to_string(), "03.00.004", "Elementary flow"),
            flow_doc(&flow_zero.to_string(), "03.00.004", "Elementary flow"),
            flow_doc(
                &flow_other_method.to_string(),
                "03.00.004",
                "Elementary flow",
            ),
            flow_doc(
                &flow_other_method.to_string(),
                "99.00.000",
                "Elementary flow",
            ),
            flow_doc(&flow_foreign.to_string(), "00.00.001", "Elementary flow"),
            fp_doc,
            ug_doc,
        ],
        backgrounds: vec![],
        methods: vec![DatasetRef {
            id: method_1.to_string(),
            version: "01.00.010".into(),
        }],
        amount: 1.0,
        cutoffs: vec![],
        limits: local::LocalLimits::default(),
    }
}

#[test]
fn verified_methods_from_static_distinguishes_complete_vs_partial_static_bundles() {
    use crate::study::VerifiedCanonicalCatalog;

    let (complete_bundle, partial_bundle, model_input) = static_bundle_two_method_fixture();
    assert!(complete_bundle.has_complete_method_catalog());
    assert!(!partial_bundle.has_complete_method_catalog());
    let bytes = serde_json::to_vec(&model_input).unwrap();

    // (1) Complete bundle: cross-method canonical catalog recognizes flow_other_method@03.00.004:Output
    // while wrong version, opposite direction, and foreign UUID remain unmappedForeign.
    let full_methods =
        VerifiedMethods::from_static(&complete_bundle, &model_input.methods).unwrap();
    let full_prepared = local::prepare(&bytes, &model_input, &full_methods).unwrap();
    assert!(full_prepared.canonical_catalog_verified);
    let full_result = local::execute(&full_prepared).unwrap();
    let full_ev = &full_result.method_mapping_evidence[0];
    assert_eq!(full_ev.characterized_flow_count, 1);
    assert_eq!(full_ev.explicit_zero_flow_count, 1);
    assert_eq!(full_ev.unmatched_flow_count, 4);
    assert_eq!(full_ev.not_applicable_canonical_flow_count, Some(1));
    assert_eq!(full_ev.unmapped_foreign_flow_count, Some(3));
    assert_eq!(full_ev.unmapped_foreign_flows.as_ref().unwrap().len(), 3);
    assert!((full_result.h[0] - 9.0).abs() < 1e-12);
    let full_ev_json = serde_json::to_value(full_ev).unwrap();
    assert_eq!(full_ev_json["notApplicableCanonicalFlowCount"], 1);
    assert_eq!(full_ev_json["unmappedForeignFlowCount"], 3);
    assert_eq!(
        full_ev_json["unmappedForeignFlows"]
            .as_array()
            .unwrap()
            .len(),
        3
    );

    // (2) Partial bundle: fails closed by omitting canonical split rather than misclassifying
    // flow_other_method as an unmapped foreign flow.
    assert!(
        VerifiedCanonicalCatalog::from_static(&partial_bundle)
            .unwrap()
            .is_none()
    );
    let partial_methods =
        VerifiedMethods::from_static(&partial_bundle, &model_input.methods).unwrap();
    let partial_prepared = local::prepare(&bytes, &model_input, &partial_methods).unwrap();
    assert!(!partial_prepared.canonical_catalog_verified);
    assert_eq!(
        partial_prepared.canonical_catalog_columns,
        Vec::<usize>::new()
    );
    let partial_result = local::execute(&partial_prepared).unwrap();
    let partial_ev = &partial_result.method_mapping_evidence[0];
    assert_eq!(partial_ev.characterized_flow_count, 1);
    assert_eq!(partial_ev.explicit_zero_flow_count, 1);
    assert_eq!(partial_ev.unmatched_flow_count, 4);
    assert_eq!(partial_ev.not_applicable_canonical_flow_count, None);
    assert_eq!(partial_ev.unmapped_foreign_flow_count, None);
    assert_eq!(partial_ev.unmapped_foreign_flows, None);
    let partial_ev_json = serde_json::to_value(partial_ev).unwrap();
    assert!(
        partial_ev_json
            .get("notApplicableCanonicalFlowCount")
            .is_none()
    );
    assert!(partial_ev_json.get("unmappedForeignFlowCount").is_none());
    assert!(partial_ev_json.get("unmappedForeignFlows").is_none());
}

#[test]
fn verified_canonical_catalog_shared_reuse_and_mismatch_guards() {
    use crate::study::VerifiedCanonicalCatalog;

    let (complete_bundle, partial_bundle, model_input) = static_bundle_two_method_fixture();
    let bytes = serde_json::to_vec(&model_input).unwrap();
    let full_methods =
        VerifiedMethods::from_static(&complete_bundle, &model_input.methods).unwrap();
    let full_prepared = local::prepare(&bytes, &model_input, &full_methods).unwrap();
    let full_result = local::execute_with_methods(&full_prepared, &full_methods).unwrap();

    // Shared VerifiedCanonicalCatalog produces byte-identical prepared output and identical
    // deterministic StudyResult (excluding wall-clock elapsedMillis).
    let shared_catalog = VerifiedCanonicalCatalog::from_static(&complete_bundle)
        .unwrap()
        .expect("complete bundle produces verified catalog");
    let shared_methods = VerifiedMethods::from_static_with_catalog(
        &complete_bundle,
        &model_input.methods,
        Some(&shared_catalog),
    )
    .unwrap();
    let shared_prepared = local::prepare(&bytes, &model_input, &shared_methods).unwrap();
    assert_eq!(
        artifact_bytes(&shared_prepared).unwrap(),
        artifact_bytes(&full_prepared).unwrap()
    );
    let mut full_norm = full_result;
    let mut shared_norm = local::execute_with_methods(&shared_prepared, &shared_methods).unwrap();
    full_norm.elapsed_millis = 0;
    shared_norm.elapsed_millis = 0;
    assert_eq!(shared_norm, full_norm);
    assert_eq!(
        serde_json::to_vec(&shared_norm).unwrap(),
        serde_json::to_vec(&full_norm).unwrap()
    );

    // Partial bundle passed with a complete bundle's shared catalog still fails closed.
    let incomplete_err = VerifiedMethods::from_static_with_catalog(
        &partial_bundle,
        &model_input.methods,
        Some(&shared_catalog),
    )
    .unwrap_err()
    .to_string();
    assert!(incomplete_err.contains("study_canonical_catalog_incomplete_bundle"));

    // Distinct complete bundle with a different source hash fails closed.
    let mut other_source = complete_bundle.source_evidence.clone();
    other_source.source_snapshot_sha256 = "f".repeat(64);
    let other_bundle = crate::static_lcia_cache::VerifiedStaticLciaBundle::from_test_parts(
        other_source,
        complete_bundle.methods.clone(),
        complete_bundle.factors_by_method.clone(),
        true,
    );
    let err = VerifiedMethods::from_static_with_catalog(
        &other_bundle,
        &model_input.methods,
        Some(&shared_catalog),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("study_canonical_catalog_source_mismatch"));
}

#[test]
fn legacy_method_mapping_evidence_round_trips_and_rejects_inconsistent_splits() {
    let legacy_json = json!({
        "methodId": "method",
        "methodVersion": "1",
        "characterizedFlowCount": 2,
        "explicitZeroFlowCount": 1,
        "unmatchedFlowCount": 1,
        "unmatchedFlows": [{
            "flowId": "f1",
            "flowVersion": "00.00.001",
            "direction": "Output",
            "amount": 3.5
        }]
    });
    let parsed: MethodMappingEvidence = serde_json::from_value(legacy_json.clone()).unwrap();
    assert_eq!(parsed.not_applicable_canonical_flow_count, None);
    assert_eq!(parsed.unmapped_foreign_flow_count, None);
    assert_eq!(parsed.unmapped_foreign_flows, None);
    let round_tripped = serde_json::to_value(&parsed).unwrap();
    assert_eq!(round_tripped, legacy_json);

    // Partial split fields must fail closed.
    let partial_split = json!({
        "methodId": "method",
        "methodVersion": "1",
        "characterizedFlowCount": 0,
        "explicitZeroFlowCount": 0,
        "unmatchedFlowCount": 1,
        "unmatchedFlows": [{
            "flowId": "f1",
            "flowVersion": "1",
            "direction": "Output",
            "amount": 1.0
        }],
        "notApplicableCanonicalFlowCount": 1
    });
    assert!(
        serde_json::from_value::<MethodMappingEvidence>(partial_split)
            .unwrap_err()
            .to_string()
            .contains("study_mapping_evidence_partial_canonical_split")
    );

    // Contradictory canonical split sum must fail closed.
    let bad_sum = json!({
        "methodId": "method",
        "methodVersion": "1",
        "characterizedFlowCount": 0,
        "explicitZeroFlowCount": 0,
        "unmatchedFlowCount": 1,
        "unmatchedFlows": [{
            "flowId": "f1",
            "flowVersion": "1",
            "direction": "Output",
            "amount": 1.0
        }],
        "notApplicableCanonicalFlowCount": 0,
        "unmappedForeignFlowCount": 0,
        "unmappedForeignFlows": []
    });
    assert!(
        serde_json::from_value::<MethodMappingEvidence>(bad_sum)
            .unwrap_err()
            .to_string()
            .contains("study_mapping_evidence_canonical_split_mismatch")
    );

    // Foreign flow absent from unmatchedFlows must fail closed.
    let foreign_not_subset = json!({
        "methodId": "method",
        "methodVersion": "1",
        "characterizedFlowCount": 0,
        "explicitZeroFlowCount": 0,
        "unmatchedFlowCount": 1,
        "unmatchedFlows": [{
            "flowId": "f1",
            "flowVersion": "1",
            "direction": "Output",
            "amount": 1.0
        }],
        "notApplicableCanonicalFlowCount": 0,
        "unmappedForeignFlowCount": 1,
        "unmappedForeignFlows": [{
            "flowId": "f2",
            "flowVersion": "1",
            "direction": "Output",
            "amount": 1.0
        }]
    });
    assert!(
        serde_json::from_value::<MethodMappingEvidence>(foreign_not_subset)
            .unwrap_err()
            .to_string()
            .contains("study_mapping_evidence_foreign_not_in_unmatched")
    );
}

#[test]
fn method_mapping_evidence_rejects_duplicates_and_amount_mismatches() {
    // Duplicate elementary-flow identities in unmatchedFlows (same or differing amounts) must fail closed,
    // preventing one identity from being classified as both canonical and foreign.
    for second_amount in [1.0, 2.0] {
        let duplicate_unmatched = json!({
            "methodId": "method",
            "methodVersion": "1",
            "characterizedFlowCount": 0,
            "explicitZeroFlowCount": 0,
            "unmatchedFlowCount": 2,
            "unmatchedFlows": [
                {"flowId": "f1", "flowVersion": "1", "direction": "Output", "amount": 1.0},
                {"flowId": "f1", "flowVersion": "1", "direction": "Output", "amount": second_amount}
            ],
            "notApplicableCanonicalFlowCount": 1,
            "unmappedForeignFlowCount": 1,
            "unmappedForeignFlows": [
                {"flowId": "f1", "flowVersion": "1", "direction": "Output", "amount": 1.0}
            ]
        });
        assert!(
            serde_json::from_value::<MethodMappingEvidence>(duplicate_unmatched)
                .unwrap_err()
                .to_string()
                .contains("study_mapping_evidence_duplicate_unmatched_flow")
        );
    }

    // Duplicate elementary-flow identities in unmappedForeignFlows must fail closed.
    let duplicate_foreign = json!({
        "methodId": "method",
        "methodVersion": "1",
        "characterizedFlowCount": 0,
        "explicitZeroFlowCount": 0,
        "unmatchedFlowCount": 2,
        "unmatchedFlows": [
            {"flowId": "f1", "flowVersion": "1", "direction": "Output", "amount": 1.0},
            {"flowId": "f2", "flowVersion": "1", "direction": "Output", "amount": 1.0}
        ],
        "notApplicableCanonicalFlowCount": 0,
        "unmappedForeignFlowCount": 2,
        "unmappedForeignFlows": [
            {"flowId": "f1", "flowVersion": "1", "direction": "Output", "amount": 1.0},
            {"flowId": "f1", "flowVersion": "1", "direction": "Output", "amount": 1.0}
        ]
    });
    assert!(
        serde_json::from_value::<MethodMappingEvidence>(duplicate_foreign)
            .unwrap_err()
            .to_string()
            .contains("study_mapping_evidence_duplicate_foreign_flow")
    );

    // Foreign entry with mismatched amount against unmatchedFlows must fail closed.
    let foreign_amount_mismatch = json!({
        "methodId": "method",
        "methodVersion": "1",
        "characterizedFlowCount": 0,
        "explicitZeroFlowCount": 0,
        "unmatchedFlowCount": 1,
        "unmatchedFlows": [
            {"flowId": "f1", "flowVersion": "1", "direction": "Output", "amount": 1.0}
        ],
        "notApplicableCanonicalFlowCount": 0,
        "unmappedForeignFlowCount": 1,
        "unmappedForeignFlows": [
            {"flowId": "f1", "flowVersion": "1", "direction": "Output", "amount": 2.0}
        ]
    });
    assert!(
        serde_json::from_value::<MethodMappingEvidence>(foreign_amount_mismatch)
            .unwrap_err()
            .to_string()
            .contains("study_mapping_evidence_foreign_amount_mismatch")
    );
}

#[test]
fn method_mapping_evidence_rejects_explicit_null_canonical_split_fields() {
    // Explicit JSON `null` on optional canonical-split fields must fail closed rather than
    // silently downgrading malformed split evidence to legacy format.
    for null_case in [
        json!({
            "methodId": "method",
            "methodVersion": "1",
            "characterizedFlowCount": 0,
            "explicitZeroFlowCount": 0,
            "unmatchedFlowCount": 1,
            "unmatchedFlows": [{"flowId": "f1", "flowVersion": "1", "direction": "Output", "amount": 1.0}],
            "unmappedForeignFlowCount": null
        }),
        json!({
            "methodId": "method",
            "methodVersion": "1",
            "characterizedFlowCount": 0,
            "explicitZeroFlowCount": 0,
            "unmatchedFlowCount": 1,
            "unmatchedFlows": [{"flowId": "f1", "flowVersion": "1", "direction": "Output", "amount": 1.0}],
            "notApplicableCanonicalFlowCount": null,
            "unmappedForeignFlowCount": null,
            "unmappedForeignFlows": null
        }),
        json!({
            "methodId": "method",
            "methodVersion": "1",
            "characterizedFlowCount": 0,
            "explicitZeroFlowCount": 0,
            "unmatchedFlowCount": 1,
            "unmatchedFlows": [{"flowId": "f1", "flowVersion": "1", "direction": "Output", "amount": 1.0}],
            "notApplicableCanonicalFlowCount": 0,
            "unmappedForeignFlowCount": 1,
            "unmappedForeignFlows": null
        }),
    ] {
        assert!(serde_json::from_value::<MethodMappingEvidence>(null_case).is_err());
    }
}

#[test]
fn hosted_prepared_input_is_byte_compatible_and_rejects_local_catalog_tampering() {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    let bytes = serde_json::to_vec(&single()).unwrap();
    let base_methods = methods();
    let mut catalog_methods = methods();
    catalog_methods.canonical_catalog_flows = Some(Arc::new(BTreeSet::from([(
        DatasetRef {
            id: "emission".into(),
            version: "1".into(),
        },
        "Output".into(),
    )])));

    let hosted_plain = prepare(&bytes, &base_methods, &Bounds::default()).unwrap();
    let hosted_with_catalog = prepare(&bytes, &catalog_methods, &Bounds::default()).unwrap();
    assert_eq!(
        artifact_bytes(&hosted_plain).unwrap(),
        artifact_bytes(&hosted_with_catalog).unwrap()
    );
    let hosted_json = serde_json::to_value(&hosted_plain).unwrap();
    assert!(hosted_json.get("canonicalCatalogVerified").is_none());
    assert!(hosted_json.get("canonicalCatalogColumns").is_none());

    // Hosted execution rejects canonicalCatalogVerified=true or non-empty canonicalCatalogColumns
    // even when identities are recomputed consistently.
    let rehash = |input: &mut PreparedInput| {
        let (model_hash, input_hash) = super::compile::identities(input).unwrap();
        input.model_hash = model_hash;
        input.input_hash = input_hash;
    };
    let mut tampered_hosted = hosted_plain.clone();
    tampered_hosted.canonical_catalog_verified = true;
    rehash(&mut tampered_hosted);
    assert!(
        execute(&tampered_hosted)
            .unwrap_err()
            .to_string()
            .contains("study_execution_contract")
    );

    // Local execution rejects canonicalCatalogColumns when canonicalCatalogVerified=false,
    // and rejects unsorted or out-of-bounds columns even with consistent identities.
    let local_model = foreground_background();
    let local_bytes = serde_json::to_vec(&local_model).unwrap();
    let local_prepared = local::prepare(&local_bytes, &local_model, &catalog_methods).unwrap();
    let mut unverified_cols = local_prepared.clone();
    unverified_cols.canonical_catalog_verified = false;
    rehash(&mut unverified_cols);
    assert!(
        local::execute(&unverified_cols)
            .unwrap_err()
            .to_string()
            .contains("study_execution_contract")
    );
    let mut oob_cols = local_prepared.clone();
    oob_cols.canonical_catalog_columns = vec![99];
    rehash(&mut oob_cols);
    assert!(
        local::execute(&oob_cols)
            .unwrap_err()
            .to_string()
            .contains("study_matrix_dimensions")
    );
    let mut dup_cols = local_prepared;
    dup_cols.canonical_catalog_columns = vec![0, 0];
    rehash(&mut dup_cols);
    assert!(
        local::execute(&dup_cols)
            .unwrap_err()
            .to_string()
            .contains("study_matrix_dimensions")
    );
}

#[test]
fn mutated_or_truncated_static_bundle_fails_closed_on_catalog_completeness() {
    use crate::static_lcia_cache::{StaticLciaDirection, StaticLciaFactor};
    use crate::study::VerifiedCanonicalCatalog;
    use uuid::Uuid;

    let (complete_bundle, _, model_input) = static_bundle_two_method_fixture();
    let shared_catalog = VerifiedCanonicalCatalog::from_static(&complete_bundle)
        .unwrap()
        .expect("complete catalog");
    let method_2 = complete_bundle.methods[1].method_id;

    // 1. Truncating an unselected method's factor vector invalidates completeness and rejects reuse.
    let mut truncated = complete_bundle.clone();
    truncated
        .factors_by_method
        .get_mut(&method_2)
        .unwrap()
        .clear();
    assert!(!truncated.has_complete_method_catalog());
    assert!(
        VerifiedCanonicalCatalog::from_static(&truncated)
            .unwrap_err()
            .to_string()
            .contains("study_static_bundle_tampered")
    );
    assert!(
        VerifiedMethods::from_static_with_catalog(
            &truncated,
            &model_input.methods,
            Some(&shared_catalog)
        )
        .unwrap_err()
        .to_string()
        .contains("study_static_bundle_tampered")
    );

    // 2. Removing a method from both methods and factors_by_method invalidates completeness,
    // even if source_evidence.method_count is also edited.
    let mut dropped = complete_bundle.clone();
    dropped.methods.pop();
    dropped.factors_by_method.remove(&method_2);
    assert!(!dropped.has_complete_method_catalog());
    dropped.source_evidence.method_count = 1;
    assert!(!dropped.has_complete_method_catalog());

    // 3. Adding an undeclared map entry invalidates completeness.
    let mut extra_key = complete_bundle.clone();
    extra_key.factors_by_method.insert(
        Uuid::from_u128(0x9999_0000_0000_4000_8000_0000_0000_0001),
        vec![StaticLciaFactor {
            flow_id: Uuid::from_u128(0x9999_0000_0000_4000_8000_0000_0000_0002),
            flow_version: "03.00.004".into(),
            direction: StaticLciaDirection::Output,
            value: 1.0,
        }],
    );
    assert!(!extra_key.has_complete_method_catalog());

    // 4. Mutating a factor identity in place without changing length invalidates completeness.
    let mut edited_factor = complete_bundle.clone();
    edited_factor.factors_by_method.get_mut(&method_2).unwrap()[0].flow_id =
        Uuid::from_u128(0x8888_0000_0000_4000_8000_0000_0000_0001);
    assert!(!edited_factor.has_complete_method_catalog());

    // 5. Mutating any verified StaticLciaMethod metadata field, reordering methods, or modifying a
    // selected singleton factor value invalidates the bundle and fails closed during selection.
    for field in 0..5 {
        let mut edited_meta = complete_bundle.clone();
        match field {
            0 => edited_meta.methods[0].artifact_locator_id = Uuid::from_u128(0x7777),
            1 => edited_meta.methods[0].artifact_filename = "tampered.json".into(),
            2 => edited_meta.methods[0].name = "Tampered Name".into(),
            3 => edited_meta.methods[0].unit = "tampered unit".into(),
            _ => edited_meta.methods.swap(0, 1),
        }
        assert!(!edited_meta.has_complete_method_catalog());
        assert!(
            VerifiedMethods::from_static(&edited_meta, &model_input.methods)
                .unwrap_err()
                .to_string()
                .contains("study_static_bundle_tampered")
        );
    }

    let method_1 = complete_bundle.methods[0].method_id;
    let mut mutated_value = complete_bundle;
    mutated_value.factors_by_method.get_mut(&method_1).unwrap()[0].value = 45.0;
    assert!(!mutated_value.has_complete_method_catalog());
    assert!(
        VerifiedMethods::from_static(&mutated_value, &model_input.methods)
            .unwrap_err()
            .to_string()
            .contains("study_static_bundle_tampered")
    );
    assert!(
        VerifiedMethods::from_static_without_catalog(&mutated_value, &model_input.methods)
            .unwrap_err()
            .to_string()
            .contains("study_static_bundle_tampered")
    );
}

#[test]
fn local_prepared_input_rejects_fabricated_catalog_and_revalidates_replay() {
    let (complete_bundle, partial_bundle, model_input) = static_bundle_two_method_fixture();
    let bytes = serde_json::to_vec(&model_input).unwrap();
    let full_methods =
        VerifiedMethods::from_static(&complete_bundle, &model_input.methods).unwrap();
    let partial_methods =
        VerifiedMethods::from_static(&partial_bundle, &model_input.methods).unwrap();
    let prepared = local::prepare(&bytes, &model_input, &full_methods).unwrap();
    assert_eq!(prepared.canonical_catalog_columns.len(), 3);

    let rehash = |input: &mut PreparedInput| {
        let (model_hash, input_hash) = super::compile::identities(input).unwrap();
        input.model_hash = model_hash;
        input.input_hash = input_hash;
    };

    // 1. Clearing canonical_catalog_columns (dropping matched columns) while keeping
    // canonical_catalog_verified=true and rehashing must fail closed.
    let mut cleared = prepared.clone();
    cleared.canonical_catalog_columns.clear();
    rehash(&mut cleared);
    assert!(
        local::execute(&cleared)
            .unwrap_err()
            .to_string()
            .contains("study_execution_contract")
    );

    // 2. Dropping only the unselected-method canonical column (keeping matched columns intact)
    // and rehashing must fail closed via runtime attestation.
    let unmatched = &prepared.unmatched_factor_columns[0];
    let mut dropped_unselected = prepared.clone();
    dropped_unselected
        .canonical_catalog_columns
        .retain(|col| unmatched.binary_search(col).is_err());
    assert_eq!(dropped_unselected.canonical_catalog_columns.len(), 2);
    rehash(&mut dropped_unselected);
    assert!(
        local::execute(&dropped_unselected)
            .unwrap_err()
            .to_string()
            .contains("study_canonical_catalog_unattested")
    );

    // 3. Deserialized local PreparedInput loses in-memory attestation: blind local::execute fails,
    // while execute_with_methods revalidates against trusted VerifiedMethods.
    let raw_bytes = artifact_bytes(&prepared).unwrap();
    let decoded: PreparedInput = super::json::from_slice(&raw_bytes).unwrap();
    assert!(
        local::execute(&decoded)
            .unwrap_err()
            .to_string()
            .contains("study_canonical_catalog_unattested")
    );
    let replayed = local::execute_with_methods(&decoded, &full_methods).unwrap();
    assert_eq!(
        replayed.method_mapping_evidence[0].not_applicable_canonical_flow_count,
        Some(1)
    );
    assert!(
        local::execute_with_methods(&decoded, &partial_methods)
            .unwrap_err()
            .to_string()
            .contains("study_canonical_catalog_unverified")
    );
    assert!(
        local::execute_with_methods(&dropped_unselected, &full_methods)
            .unwrap_err()
            .to_string()
            .contains("study_canonical_catalog_mismatch")
    );
}

#[test]
fn local_replay_rejects_downgraded_catalog_and_tampered_method_evidence() {
    let (complete_bundle, partial_bundle, model_input) = static_bundle_two_method_fixture();
    let bytes = serde_json::to_vec(&model_input).unwrap();
    let full_methods =
        VerifiedMethods::from_static(&complete_bundle, &model_input.methods).unwrap();
    let partial_methods =
        VerifiedMethods::from_static(&partial_bundle, &model_input.methods).unwrap();
    let prepared = local::prepare(&bytes, &model_input, &full_methods).unwrap();
    let rehash = |input: &mut PreparedInput| {
        let (model_hash, input_hash) = super::compile::identities(input).unwrap();
        input.model_hash = model_hash;
        input.input_hash = input_hash;
    };

    // 1. Downgrade attack: stripping canonicalCatalogVerified & canonicalCatalogColumns + rehashing
    // must fail both blind execute and trusted execute_with_methods.
    let mut stripped = prepared.clone();
    stripped.canonical_catalog_verified = false;
    stripped.canonical_catalog_columns.clear();
    rehash(&mut stripped);
    let stripped_decoded: PreparedInput =
        super::json::from_slice(&artifact_bytes(&stripped).unwrap()).unwrap();
    assert!(
        local::execute(&stripped_decoded)
            .unwrap_err()
            .to_string()
            .contains("study_canonical_catalog_unattested")
    );
    assert!(
        local::execute_with_methods(&stripped_decoded, &full_methods)
            .unwrap_err()
            .to_string()
            .contains("study_canonical_catalog_downgraded")
    );

    // 2. Deserialized catalog-less artifact requires trusted replay matching partial methods.
    let partial_prepared = local::prepare(&bytes, &model_input, &partial_methods).unwrap();
    let partial_decoded: PreparedInput =
        super::json::from_slice(&artifact_bytes(&partial_prepared).unwrap()).unwrap();
    assert!(
        local::execute(&partial_decoded)
            .unwrap_err()
            .to_string()
            .contains("study_canonical_catalog_unattested")
    );
    assert!(local::execute_with_methods(&partial_decoded, &partial_methods).is_ok());
    assert!(
        local::execute_with_methods(&partial_decoded, &full_methods)
            .unwrap_err()
            .to_string()
            .contains("study_canonical_catalog_downgraded")
    );
}

#[test]
fn local_replay_revalidates_selected_methods_factors_and_unmatched_columns() {
    let (complete_bundle, _, model_input) = static_bundle_two_method_fixture();
    let bytes = serde_json::to_vec(&model_input).unwrap();
    let full_methods =
        VerifiedMethods::from_static(&complete_bundle, &model_input.methods).unwrap();
    let prepared = local::prepare(&bytes, &model_input, &full_methods).unwrap();
    let rehash = |input: &mut PreparedInput| {
        let (model_hash, input_hash) = super::compile::identities(input).unwrap();
        input.model_hash = model_hash;
        input.input_hash = input_hash;
    };

    // 1. Removing an unmatched canonical column from unmatchedFactorColumns[0] (turning it into a
    // fake explicit-zero factor) must fail trusted replay.
    let mut removed_unmatched = prepared.clone();
    let canonical_unmatched_col = removed_unmatched.unmatched_factor_columns[0]
        .iter()
        .copied()
        .find(|col| {
            removed_unmatched
                .canonical_catalog_columns
                .binary_search(col)
                .is_ok()
        })
        .expect("canonical unmatched column");
    removed_unmatched.unmatched_factor_columns[0].retain(|&col| col != canonical_unmatched_col);
    rehash(&mut removed_unmatched);
    assert!(
        local::execute_with_methods(&removed_unmatched, &full_methods)
            .unwrap_err()
            .to_string()
            .contains("study_replay_unmatched_mismatch")
    );

    // 4. Marking an explicit-zero factor column as unmatched must fail trusted replay.
    let mut fake_unmatched = prepared.clone();
    let explicit_zero_col = (0..fake_unmatched.numeric.inventory_axes.len())
        .find(|&col| {
            fake_unmatched.numeric.c[0][col] == 0.0
                && fake_unmatched.unmatched_factor_columns[0]
                    .binary_search(&col)
                    .is_err()
        })
        .expect("explicit zero column");
    fake_unmatched.unmatched_factor_columns[0].push(explicit_zero_col);
    fake_unmatched.unmatched_factor_columns[0].sort_unstable();
    rehash(&mut fake_unmatched);
    assert!(
        local::execute_with_methods(&fake_unmatched, &full_methods)
            .unwrap_err()
            .to_string()
            .contains("study_replay_unmatched_mismatch")
    );

    // 5. Altering a characterization coefficient or swapping selected methods must fail replay.
    let mut altered_c = prepared.clone();
    let char_col = (0..altered_c.numeric.inventory_axes.len())
        .find(|&col| altered_c.numeric.c[0][col] != 0.0)
        .expect("characterized column");
    altered_c.numeric.c[0][char_col] += 1.0;
    rehash(&mut altered_c);
    assert!(
        local::execute_with_methods(&altered_c, &full_methods)
            .unwrap_err()
            .to_string()
            .contains("study_replay_factors_mismatch")
    );
    let other_method_ref = vec![DatasetRef {
        id: complete_bundle.methods[1].method_id.to_string(),
        version: complete_bundle.methods[1].method_version.clone(),
    }];
    let other_methods = VerifiedMethods::from_static(&complete_bundle, &other_method_ref).unwrap();
    assert!(
        local::execute_with_methods(&prepared, &other_methods)
            .unwrap_err()
            .to_string()
            .contains("study_replay_methods_mismatch")
    );

    // 4. Duplicate inventory axis identities on replayed PreparedInput must fail closed before
    // solving so replay can never produce unserializable duplicate unmatchedFlows.
    let mut dup_inventory = prepared;
    let foreign_cols: Vec<usize> = dup_inventory.unmatched_factor_columns[0]
        .iter()
        .copied()
        .filter(|col| {
            dup_inventory
                .canonical_catalog_columns
                .binary_search(col)
                .is_err()
        })
        .collect();
    assert!(foreign_cols.len() >= 2);
    dup_inventory.numeric.inventory_axes[foreign_cols[1]] =
        dup_inventory.numeric.inventory_axes[foreign_cols[0]].clone();
    rehash(&mut dup_inventory);
    let dup_decoded: PreparedInput =
        super::json::from_slice(&artifact_bytes(&dup_inventory).unwrap()).unwrap();
    assert!(
        local::execute_with_methods(&dup_decoded, &full_methods)
            .unwrap_err()
            .to_string()
            .contains("study_duplicate_inventory_axis")
    );
}

#[test]
fn local_replay_rejects_truncated_c_matrix_without_panicking_and_batch_handle_matches() {
    use crate::study::VerifiedBundleCatalog;

    let (complete_bundle, _, model_input) = static_bundle_two_method_fixture();
    let bytes = serde_json::to_vec(&model_input).unwrap();
    let full_methods =
        VerifiedMethods::from_static(&complete_bundle, &model_input.methods).unwrap();
    let prepared = local::prepare(&bytes, &model_input, &full_methods).unwrap();

    // Truncated or missing characterization matrix rows with non-empty unmatchedFactorColumns must
    // return study_matrix_dimensions cleanly without panicking on indexing.
    for truncate_rows in [false, true] {
        let mut malformed = prepared.clone();
        if truncate_rows {
            malformed.numeric.c.clear();
        } else {
            malformed.numeric.c[0].truncate(1);
        }
        let (model_hash, input_hash) = super::compile::identities(&malformed).unwrap();
        malformed.model_hash = model_hash;
        malformed.input_hash = input_hash;
        let decoded: PreparedInput =
            super::json::from_slice(&artifact_bytes(&malformed).unwrap()).unwrap();
        assert!(
            local::execute(&decoded)
                .unwrap_err()
                .to_string()
                .contains("study_matrix_dimensions")
        );
        assert!(
            local::execute_with_methods(&decoded, &full_methods)
                .unwrap_err()
                .to_string()
                .contains("study_matrix_dimensions")
        );
    }

    // Borrowed VerifiedBundleCatalog reuses one proof check across selections with identical output.
    let batch_catalog = VerifiedBundleCatalog::from_static(&complete_bundle)
        .unwrap()
        .expect("complete bundle produces batch handle");
    let batch_methods = batch_catalog.select_methods(&model_input.methods).unwrap();
    let batch_prepared = local::prepare(&bytes, &model_input, &batch_methods).unwrap();
    assert_eq!(
        artifact_bytes(&batch_prepared).unwrap(),
        artifact_bytes(&prepared).unwrap()
    );
}

#[test]
fn hosted_decode_prepared_rejects_local_fields_and_preflight_matches_artifact_budget() {
    let hosted_bytes = serde_json::to_vec(&single()).unwrap();
    let hosted_prepared = prepare(&hosted_bytes, &methods(), &Bounds::default()).unwrap();
    let mut hosted_value = serde_json::to_value(&hosted_prepared).unwrap();
    hosted_value["canonicalCatalogVerified"] = json!(false);
    hosted_value["canonicalCatalogColumns"] = json!([]);
    let explicit_false_bytes = serde_json::to_vec(&hosted_value).unwrap();
    assert!(
        decode_prepared(
            &explicit_false_bytes,
            &sha256(&explicit_false_bytes),
            &Bounds::default()
        )
        .unwrap_err()
        .to_string()
        .contains("study_hosted_local_fields_forbidden")
    );

    let mut hosted_unmatched = serde_json::to_value(&hosted_prepared).unwrap();
    hosted_unmatched["unmatchedFactorColumns"] = json!([]);
    let unmatched_bytes = serde_json::to_vec(&hosted_unmatched).unwrap();
    assert!(
        decode_prepared(
            &unmatched_bytes,
            &sha256(&unmatched_bytes),
            &Bounds::default()
        )
        .unwrap_err()
        .to_string()
        .contains("study_hosted_local_fields_forbidden")
    );

    let mut hosted_rehashed = hosted_prepared;
    hosted_rehashed.canonical_catalog_verified = true;
    let (model_hash, input_hash) = super::compile::identities(&hosted_rehashed).unwrap();
    hosted_rehashed.model_hash = model_hash;
    hosted_rehashed.input_hash = input_hash;
    let rehashed_bytes = serde_json::to_vec(&hosted_rehashed).unwrap();
    assert!(
        decode_prepared(
            &rehashed_bytes,
            &sha256(&rehashed_bytes),
            &Bounds::default()
        )
        .unwrap_err()
        .to_string()
        .contains("study_hosted_local_fields_forbidden")
    );

    // Preflight and calculation share complete-catalog PreparedInput sizing so a budget between
    // catalog-less and catalog-verified sizes cannot pass preflight and then fail calculation.
    let (complete_bundle, _, mut model_input) = static_bundle_two_method_fixture();
    let base_bytes = serde_json::to_vec(&model_input).unwrap();
    let without_catalog =
        VerifiedMethods::from_static_without_catalog(&complete_bundle, &model_input.methods)
            .unwrap();
    let with_catalog =
        VerifiedMethods::from_static(&complete_bundle, &model_input.methods).unwrap();
    let no_cat_size =
        artifact_bytes(&local::prepare(&base_bytes, &model_input, &without_catalog).unwrap())
            .unwrap()
            .len();
    let with_cat_size =
        artifact_bytes(&local::prepare(&base_bytes, &model_input, &with_catalog).unwrap())
            .unwrap()
            .len();
    assert!(with_cat_size > no_cat_size);

    model_input.limits.max_artifact_bytes = no_cat_size;
    let tight_bytes = serde_json::to_vec(&model_input).unwrap();
    assert!(
        local::preflight(&tight_bytes, &model_input, &with_catalog)
            .unwrap_err()
            .to_string()
            .contains("study_artifact_limit")
    );
    assert!(
        local::prepare(&tight_bytes, &model_input, &with_catalog)
            .unwrap_err()
            .to_string()
            .contains("study_artifact_limit")
    );
}

#[test]
fn method_mapping_evidence_enforces_symmetric_serialize_validation_and_nonzero_finite_amounts() {
    use super::contracts::UnmatchedElementaryFlow;

    // Deserialize rejects zero and negative-zero unmatched amounts.
    for zero_json in [json!(0.0), json!(-0.0)] {
        let payload = json!({
            "methodId": "method",
            "methodVersion": "1",
            "characterizedFlowCount": 0,
            "explicitZeroFlowCount": 0,
            "unmatchedFlowCount": 1,
            "unmatchedFlows": [{
                "flowId": "f1",
                "flowVersion": "1",
                "direction": "Output",
                "amount": zero_json
            }]
        });
        assert!(
            serde_json::from_value::<MethodMappingEvidence>(payload)
                .unwrap_err()
                .to_string()
                .contains("study_mapping_evidence_invalid_amount")
        );
    }

    // Serialize rejects malformed in-memory structs (partial split, bad sum, nonfinite/zero amount).
    let valid_flow = UnmatchedElementaryFlow {
        flow_id: "f1".into(),
        flow_version: "1".into(),
        direction: "Output".into(),
        amount: 1.5,
    };
    let mut partial_split = MethodMappingEvidence {
        method_id: "method".into(),
        method_version: "1".into(),
        characterized_flow_count: 0,
        explicit_zero_flow_count: 0,
        unmatched_flow_count: 1,
        unmatched_flows: vec![valid_flow.clone()],
        not_applicable_canonical_flow_count: Some(1),
        unmapped_foreign_flow_count: None,
        unmapped_foreign_flows: None,
    };
    assert!(
        serde_json::to_vec(&partial_split)
            .unwrap_err()
            .to_string()
            .contains("study_mapping_evidence_partial_canonical_split")
    );
    partial_split.unmapped_foreign_flow_count = Some(1);
    partial_split.unmapped_foreign_flows = Some(vec![valid_flow.clone()]);
    assert!(
        serde_json::to_vec(&partial_split)
            .unwrap_err()
            .to_string()
            .contains("study_mapping_evidence_canonical_split_mismatch")
    );

    for bad_amount in [0.0, -0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut bad_flow = valid_flow.clone();
        bad_flow.amount = bad_amount;
        let bad_ev = MethodMappingEvidence {
            method_id: "method".into(),
            method_version: "1".into(),
            characterized_flow_count: 0,
            explicit_zero_flow_count: 0,
            unmatched_flow_count: 1,
            unmatched_flows: vec![bad_flow],
            not_applicable_canonical_flow_count: None,
            unmapped_foreign_flow_count: None,
            unmapped_foreign_flows: None,
        };
        assert!(
            serde_json::to_vec(&bad_ev)
                .unwrap_err()
                .to_string()
                .contains("study_mapping_evidence_invalid_amount")
        );
    }
}

#[test]
fn background_reference_is_not_relabelled_as_another_product_or_direction() {
    for change in 0..5 {
        let mut input = foreground_background();
        let bg = &mut input.datasets[1]["processDataSet"];
        match change {
            0 => {
                bg["processInformation"]["quantitativeReference"]["referenceToReferenceFlow"] =
                    json!("original");
            }
            1 => bg["exchanges"]["exchange"][0]["referenceToFlowDataSet"]["@version"] = json!("2"),
            2 => bg["exchanges"]["exchange"][0]["exchangeDirection"] = json!("Input"),
            3 => {
                bg["processInformation"]["quantitativeReference"]["referenceToReferenceFlow"] =
                    json!("absent");
            }
            _ => {
                let duplicate = bg["exchanges"]["exchange"][0].clone();
                bg["exchanges"]["exchange"]
                    .as_array_mut()
                    .unwrap()
                    .push(duplicate);
            }
        }
        let error = compile(&input).unwrap_err().to_string();
        assert!(
            error.contains(if change < 3 {
                "local_background_reference_mismatch"
            } else {
                "local_background_reference_missing"
            }),
            "{error}"
        );
        assert!(error.contains("instance=b"), "{error}");
        if change < 3 {
            assert!(error.contains("actual_flow=feed"), "{error}");
        }
    }
}

fn proxy_input(ratio: f64, direct: f64) -> ModelInput {
    let mut input = foreground_background();
    let flow = input
        .datasets
        .iter()
        .find(|d| {
            d["flowDataSet"]["flowInformation"]["dataSetInformation"]["common:UUID"] == "feed"
        })
        .unwrap()
        .clone();
    let mut adapted = flow;
    adapted["flowDataSet"]["flowInformation"]["dataSetInformation"]["common:UUID"] =
        json!("adapted");
    input.datasets.push(adapted);
    input.datasets[0]["processDataSet"]["exchanges"]["exchange"][1]["referenceToFlowDataSet"] =
        reference("adapted");
    let proxy = process(
        "proxy",
        vec![
            raw_exchange("p", "adapted", "Output", 1.0),
            raw_exchange("i", "feed", "Input", ratio),
            raw_exchange("e", "emission", "Output", direct),
        ],
    );
    input
        .datasets
        .push(serde_json::from_str(&proxy.json).unwrap());
    let instances = &mut input.model["lifeCycleModelDataSet"]["lifeCycleModelInformation"]["technology"]
        ["processes"]["processInstance"];
    instances[1]["connections"]["outputExchange"] = json!([connection("feed", "c")]);
    instances.as_array_mut().unwrap().push(instance(
        "c",
        "proxy",
        json!([connection("adapted", "a")]),
    ));
    input
}

#[test]
fn ordinary_proxy_and_physical_conversion_preserve_upstream_burdens() {
    for (ratio, direct, expected) in [(1.0, 0.0, 7.0), (1.5, 0.0, 10.0), (1.5, 2.0, 14.0)] {
        let mut input = proxy_input(ratio, direct);
        // Foreground needs 2 adapted units and emits 1; background emits 6 per 2 feed.
        // Independent inventory: 1 + 2 * (ratio * 3 + direct).
        for demand in [1.0, 3.0] {
            input.amount = demand;
            let prepared = compile(&input).unwrap();
            let result = local::execute(&prepared).unwrap();
            assert_eq!(prepared.numeric.views.len(), 3);
            assert_eq!(result.g, vec![expected * demand]);
            assert_eq!(result.h, vec![2.0 * expected * demand]);
        }
    }
}

#[test]
fn proxy_does_not_relax_exact_connection_ports_or_units() {
    for change in 0..3 {
        let mut input = proxy_input(1.0, 0.0);
        match change {
            0 => {
                input.model["lifeCycleModelDataSet"]["lifeCycleModelInformation"]["technology"]["processes"]
                    ["processInstance"][1]["connections"]["outputExchange"][0]["@version"] =
                    json!("2");
            }
            1 => {
                input.datasets[1]["processDataSet"]["exchanges"]["exchange"][0]["exchangeDirection"] =
                    json!("Input");
            }
            _ => {
                input.backgrounds[0]["data"]["result"]["quantitativeReference"]["unit"]["name"] =
                    json!("g");
            }
        }
        let error = compile(&input).unwrap_err().to_string();
        if change == 0 {
            assert!(
                error.contains("instance=b flow=feed version=2 direction=Output matches=0"),
                "{error}"
            );
        } else if change == 1 {
            assert!(
                error.contains("local_background_reference_mismatch"),
                "{error}"
            );
        } else {
            assert!(
                error.contains("study_connection_identity_mismatch"),
                "{error}"
            );
        }
    }
}

fn signed_background(
    supplier_direction: &str,
    supplier_sign: f64,
    consumer_direction: &str,
    consumer_amount: f64,
    aggregate: bool,
) -> ModelInput {
    let mut input = foreground_background();
    if supplier_direction == "Input" {
        let flow = input
            .datasets
            .iter_mut()
            .find(|d| {
                d["flowDataSet"]["flowInformation"]["dataSetInformation"]["common:UUID"] == "feed"
            })
            .unwrap();
        flow["flowDataSet"]["modellingAndValidation"]["LCIMethod"]["typeOfDataSet"] =
            json!("Waste flow");
    }
    let fg = &mut input.datasets[0]["processDataSet"]["exchanges"]["exchange"][1];
    fg["exchangeDirection"] = json!(consumer_direction);
    fg["resultingAmount"] = json!(consumer_amount);
    let bg = &mut input.datasets[1]["processDataSet"]["exchanges"]["exchange"];
    bg[0]["exchangeDirection"] = json!(supplier_direction);
    bg[0]["resultingAmount"] = json!(supplier_sign);
    bg[1]["resultingAmount"] = json!(3.0);
    let reference = &mut input.backgrounds[0]["data"]["result"]["quantitativeReference"];
    reference["direction"] = json!(supplier_direction);
    reference["value"] = json!(supplier_sign * 2.0);
    let edge = &mut input.model["lifeCycleModelDataSet"]["lifeCycleModelInformation"]["technology"]
        ["processes"]["processInstance"][1]["connections"]["outputExchange"][0];
    // Explicit ports permit treatment inputs and signed outputs; field names do not imply signs.
    edge["@exchangeId"] = json!("p");
    edge["downstreamProcess"]["@exchangeId"] = json!("i");
    if !aggregate {
        input.backgrounds.clear();
    }
    input
}

#[test]
fn signed_connections_balance_supply_treatment_and_negative_quantities() {
    for aggregate in [false, true] {
        for (sd, sa, cd, ca) in [
            ("Output", 1.0, "Input", 2.0),
            ("Input", 1.0, "Output", 2.0),
            ("Output", -1.0, "Output", 2.0),
            ("Input", -1.0, "Input", 2.0),
            ("Input", 1.0, "Input", -2.0),
            ("Output", 1.0, "Output", -2.0),
        ] {
            let mut input = signed_background(sd, sa, cd, ca, aggregate);
            for demand in [1.0, 3.0] {
                input.amount = demand;
                let result = local::execute(&compile(&input).unwrap()).unwrap();
                // 1 direct + abs(2) * 3 upstream; negative pivots do not invert burdens.
                assert_eq!(result.g, vec![7.0 * demand]);
                assert_eq!(result.h, vec![14.0 * demand]);
                assert!(result.x.iter().all(|v| *v >= 0.0));
            }
        }
    }
}

#[test]
fn same_signed_ports_explain_both_sides_without_rewriting_amounts() {
    for aggregate in [false, true] {
        for (sd, sa, cd, ca) in [
            ("Output", 1.0, "Output", 2.0),
            ("Input", 1.0, "Input", 2.0),
            ("Output", -1.0, "Input", 2.0),
            ("Input", -1.0, "Output", 2.0),
        ] {
            let input = signed_background(sd, sa, cd, ca, aggregate);
            let original = serde_json::to_value(&input).unwrap();
            let error = compile(&input).unwrap_err().to_string();
            assert!(
                error.starts_with("study_connection_direction_mismatch flow=feed version=1"),
                "{error}"
            );
            assert!(error.contains(&format!("supplier_instance=b supplier_exchange=p supplier_direction={sd} supplier_amount=")), "{error}");
            assert!(error.contains(&format!("consumer_instance=a consumer_exchange=i consumer_direction={cd} consumer_amount={ca:e} consumer_coefficient=")), "{error}");
            assert!(error.contains("supplier_coefficient="), "{error}");
            assert_eq!(serde_json::to_value(&input).unwrap(), original);
        }
    }
    // A zero demand has no sign to balance; a zero reference is still invalid.
    let zero = signed_background("Output", 1.0, "Input", 0.0, true);
    assert_eq!(
        local::execute(&compile(&zero).unwrap()).unwrap().g,
        vec![1.0]
    );
    assert!(compile(&signed_background("Output", 0.0, "Input", 2.0, true)).is_err());
}

#[test]
fn local_preflight_reports_dimensions_unmatched_flows_and_blocks_invalid_models() {
    let input = foreground_background();
    let bytes = serde_json::to_vec(&input).unwrap();
    let ok = local::preflight(&bytes, &input, &methods()).unwrap();
    assert_eq!(ok.process_count, 2);
    assert_eq!(ok.view_count, 2);
    assert_eq!(ok.inventory_count, 1);
    assert_eq!(ok.method_count, 1);
    assert!(ok.max_residual <= 1e-12);
    assert_eq!(ok.unmatched_by_method.len(), 1);
    assert_eq!(ok.unmatched_by_method[0].characterized_count, 1);
    assert_eq!(ok.unmatched_by_method[0].unmatched_count, 0);

    // Explicit zero factor counts as characterized; absent factor counts as unmatched
    // so downstream mixed-library comparisons never mistake unmapped flows for zero impact.
    let mut zero_factor = methods();
    zero_factor.factors[0][0].value = 0.0;
    let zero_report = local::preflight(&bytes, &input, &zero_factor).unwrap();
    assert_eq!(zero_report.unmatched_by_method[0].characterized_count, 1);
    assert_eq!(zero_report.unmatched_by_method[0].unmatched_count, 0);

    let mut unmapped = methods();
    unmapped.factors[0].clear();
    let unmapped_report = local::preflight(&bytes, &input, &unmapped).unwrap();
    assert_eq!(
        unmapped_report.unmatched_by_method[0].characterized_count,
        0
    );
    assert_eq!(unmapped_report.unmatched_by_method[0].unmatched_count, 1);
    assert_eq!(
        unmapped_report.unmatched_by_method[0].unmatched_flow_ids,
        vec!["emission".to_string()]
    );
    assert!(!unmapped_report.unmatched_by_method[0].truncated);

    // Incompatible unit blocks preflight without writing any artifacts.
    let mut bad_unit = foreground_background();
    bad_unit.backgrounds[0]["data"]["items"][0]["key"]["unit"]["name"] = json!("g");
    assert!(
        local::preflight(
            &serde_json::to_vec(&bad_unit).unwrap(),
            &bad_unit,
            &methods()
        )
        .unwrap_err()
        .to_string()
        .contains("inventory_unit_mismatch")
    );
}

#[test]
fn m0_scientific_cases_cover_cycles_allocation_compartments_and_paired_scenarios() {
    // 1. Cyclic technosphere A <-> B with spectral radius < 1 solves (I - A)^-1 y exactly:
    //    a outputs 1.0 prodA, consumes 0.5 prodB, emits 1.0
    //    b outputs 1.0 prodB, consumes 0.5 prodA, emits 2.0
    //    x_a = 1 / (1 - 0.25) = 4/3, x_b = 2/3, g = 4/3 * 1 + 2/3 * 2 = 8/3, h = 16/3.
    let cyclic_source = input(
        vec![
            process(
                "pa",
                vec![
                    raw_exchange("p", "prodA", "Output", 1.0),
                    raw_exchange("i", "prodB", "Input", 0.5),
                    raw_exchange("e", "emission", "Output", 1.0),
                ],
            ),
            process(
                "pb",
                vec![
                    raw_exchange("p", "prodB", "Output", 1.0),
                    raw_exchange("i", "prodA", "Input", 0.5),
                    raw_exchange("e", "emission", "Output", 2.0),
                ],
            ),
        ],
        model(json!([
            instance("a", "pa", json!([connection("prodA", "b")])),
            instance("b", "pb", json!([connection("prodB", "a")]))
        ])),
        &["prodA", "prodB", "emission"],
    );
    let cyclic = local_input(cyclic_source);
    let cyclic_res = local::execute(&compile(&cyclic).unwrap()).unwrap();
    assert!((cyclic_res.x[0] - 4.0 / 3.0).abs() <= 1e-12);
    assert!((cyclic_res.x[1] - 2.0 / 3.0).abs() <= 1e-12);
    assert!((cyclic_res.g[0] - 8.0 / 3.0).abs() <= 1e-12);
    assert!((cyclic_res.h[0] - 16.0 / 3.0).abs() <= 1e-12);

    // Singular cycle (spectral radius == 1) must fail preflight/solve.
    let mut singular = cyclic;
    singular.datasets[0]["processDataSet"]["exchanges"]["exchange"][1]["resultingAmount"] =
        json!(1.0);
    singular.datasets[1]["processDataSet"]["exchanges"]["exchange"][1]["resultingAmount"] =
        json!(1.0);
    assert!(
        local::preflight(
            &serde_json::to_vec(&singular).unwrap(),
            &singular,
            &methods()
        )
        .is_err()
    );

    // 2. Multi-output co-product explicit allocation in local mode:
    //    60% allocated to main product p (1 kg), 40% to co-product q (1 kg) -> g = 6.0, h = 12.0.
    let mut multi_e = raw_exchange("e", "emission", "Output", 10.0);
    multi_e["allocations"] = json!({
        "allocation": [
            {"@internalReferenceToCoProduct": "p", "@allocatedFraction": "60"},
            {"@internalReferenceToCoProduct": "q", "@allocatedFraction": "40"}
        ]
    });
    let multi_source = input(
        vec![process(
            "co",
            vec![
                raw_exchange("p", "product", "Output", 1.0),
                raw_exchange("q", "coproduct", "Output", 1.0),
                multi_e,
            ],
        )],
        model(json!([instance("a", "co", json!([]))])),
        &["product", "coproduct", "emission"],
    );
    let mut multi = local_input(multi_source);
    multi.cutoffs.push(Cutoff {
        port: Port {
            instance_id: "a".into(),
            exchange_id: "q".into(),
        },
        reason: "allocated co-product boundary".into(),
    });
    let multi_res = local::execute(&compile(&multi).unwrap()).unwrap();
    assert!((multi_res.g[0] - 6.0).abs() <= 1e-12);
    assert!((multi_res.h[0] - 12.0).abs() <= 1e-12);
}

#[test]
fn m0_scientific_compartments_and_paired_scenarios() {
    // 3. Distinct elementary flow directions (Output vs Input) stay on separate inventory axes.
    let two_dir_source = input(
        vec![process(
            "dirp",
            vec![
                raw_exchange("p", "product", "Output", 1.0),
                raw_exchange("e_out", "emission", "Output", 5.0),
                raw_exchange("e_in", "emission", "Input", 3.0),
            ],
        )],
        model(json!([instance("a", "dirp", json!([]))])),
        &["product", "emission"],
    );
    let two_dir = local_input(two_dir_source);
    let two_dir_bytes = serde_json::to_vec(&two_dir).unwrap();
    let two_dir_pre = local::preflight(&two_dir_bytes, &two_dir, &methods()).unwrap();
    assert_eq!(two_dir_pre.inventory_count, 2);
    // Only Output direction has factor in methods(); Input stays explicitly unmatched.
    assert_eq!(two_dir_pre.unmatched_by_method[0].characterized_count, 1);
    assert_eq!(two_dir_pre.unmatched_by_method[0].unmatched_count, 1);

    // 4. Avoided burden (negative elementary credit) & paired foreground scenario consistency.
    let mut base_scenario = foreground_background();
    let mut credit_scenario = foreground_background();
    credit_scenario.datasets[0]["processDataSet"]["exchanges"]["exchange"][2]["resultingAmount"] =
        json!(-2.0);
    let base_res = local::execute(&compile(&base_scenario).unwrap()).unwrap();
    let credit_res = local::execute(&compile(&credit_scenario).unwrap()).unwrap();
    assert_eq!(base_res.h, vec![14.0]);
    assert_eq!(credit_res.h, vec![8.0]);
    // Scaling a shared functional parameter scales paired delta linearly.
    base_scenario.amount = 2.5;
    credit_scenario.amount = 2.5;
    let base_scaled = local::execute(&compile(&base_scenario).unwrap()).unwrap();
    let credit_scaled = local::execute(&compile(&credit_scenario).unwrap()).unwrap();
    assert!(
        ((credit_scaled.h[0] - base_scaled.h[0]) - 2.5 * (credit_res.h[0] - base_res.h[0])).abs()
            <= 1e-12
    );
}
