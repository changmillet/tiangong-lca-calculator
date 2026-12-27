use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const PUBLIC_PLUS_OWNER_DRAFT_SCOPE: &str = "public_plus_owner_draft";
pub const LEGACY_SCOPE_MANIFEST_SCHEMA_VERSION: &str = "lca.data_scope.manifest.v1";
pub const LEGACY_SCOPE_PREDICATE_VERSION: &str =
    "public_state_100_or_authenticated_owner_state_0.v1";
pub const SCOPE_MANIFEST_SCHEMA_VERSION: &str = "lca.data_scope.manifest.v2";
pub const SCOPE_PREDICATE_VERSION: &str = "public_state_100_or_authenticated_owner_state_0.v2";
pub const METHOD_SOURCE_REQUEST_SCHEMA_VERSION: &str = "lca.method_factor_source.request.v2";
pub const METHOD_SOURCE_SNAPSHOT_SCHEMA_VERSION: &str = "lca.method_factor_source.snapshot.v2";
pub const STATIC_CACHE_BUNDLE_SCHEMA_VERSION: &str = "lcia.static_cache_bundle.v1";
pub const STATIC_CACHE_BUNDLE_MANIFEST_PATH: &str = "lciamethods/cache_manifest.json";
pub const CALCULATION_EVIDENCE_SCHEMA_VERSION: &str = "lca.calculation_evidence.v2";
pub const RELEASE_BUNDLE_VERSION: &str = "1.2.5";
pub const RELEASE_BUNDLE_MANIFEST_SHA256: &str =
    "5973d9693e58c6efc3d1627a091fbbc6fc22af629074391efb1d9f03b7cf3dab";
pub const RELEASE_BUNDLE_MANIFEST_CANONICAL_SHA256: &str =
    "38d88637ad72b612437688004b321d0355ebd2e3a78976fb95fc7bd0cbac5a35";
pub const RELEASE_SOURCE_SNAPSHOT_SHA256: &str =
    "f7179fce593e6242579aa1d5f9d10ece6dd96facb83881630cd50d2b0b5eec35";
pub const RELEASE_METHOD_MANIFEST_SHA256: &str =
    "e74c49ed8a328271b613f0c3029d2e42d852463346486b08fbeca3fbb2a008be";
pub const RELEASE_METHOD_IDENTITY_MANIFEST_SHA256: &str =
    "dedd7f932f8418a2babb0a9b3ac93c7c812bda4988f974859ac6981e855a0b19";
pub const RELEASE_FACTOR_MANIFEST_SHA256: &str =
    "77e7323efddb381d9cfd1f83f9b3ed81d89195632c98ded6c8d4c48fd7b77767";
pub const RELEASE_METHOD_COUNT: u64 = 25;
const REVIEWED_RELEASE_BUNDLE_MANIFEST_JSON: &str =
    include_str!("lcia_static_cache_bundle_manifest.json");
pub const RELEASE_METHOD_IDENTITIES: [(&str, &str, &str); 25] = [
    (
        "01500b74-7ffb-463e-9bd4-72f17c2263ff",
        "01.00.000",
        "01500b74-7ffb-463e-9bd4-72f17c2263ff",
    ),
    (
        "05316e7a-b254-4bea-9cf0-6bf33eb5c630",
        "01.00.000",
        "05316e7a-b254-4bea-9cf0-6bf33eb5c630",
    ),
    (
        "14af9ca7-aa1d-4832-b1d9-ab05a06dcb12",
        "01.00.000",
        "14af9ca7-aa1d-4832-b1d9-ab05a06dcb12",
    ),
    (
        "2299222a-bbd8-474f-9d4f-4dd1f18aea7c",
        "01.01.000",
        "2299222a-bbd8-474f-9d4f-4dd1f18aea7c",
    ),
    (
        "503699e0-eca9-4089-8bf8-e0f49c93e578",
        "01.01.000",
        "9ec743ea-6b00-400d-a53b-61547a3fc03c",
    ),
    (
        "6209b35f-9447-40b5-b68c-a1099e3674a0",
        "01.00.000",
        "6209b35f-9447-40b5-b68c-a1099e3674a0",
    ),
    (
        "706261af-a357-4cc0-a50a-f3033fcbd556",
        "01.00.000",
        "706261af-a357-4cc0-a50a-f3033fcbd556",
    ),
    (
        "7cfdcfcf-b222-4b26-888a-a55f9fbf7ac8",
        "01.00.000",
        "7cfdcfcf-b222-4b26-888a-a55f9fbf7ac8",
    ),
    (
        "7fce5b3a-66b8-4ce1-91e8-a925aee1f186",
        "01.00.000",
        "7fce5b3a-66b8-4ce1-91e8-a925aee1f186",
    ),
    (
        "8c3141e9-1f15-43b5-bff2-182e49893a46",
        "01.00.000",
        "8c3141e9-1f15-43b5-bff2-182e49893a46",
    ),
    (
        "9d1d43a2-e1aa-4c16-acd4-3dd8a6a2fb85",
        "01.00.000",
        "9d1d43a2-e1aa-4c16-acd4-3dd8a6a2fb85",
    ),
    (
        "b2ad6110-c78d-11e6-9d9d-cec0c932ce01",
        "01.00.010",
        "b2ad6110-c78d-11e6-9d9d-cec0c932ce01",
    ),
    (
        "b2ad6494-c78d-11e6-9d9d-cec0c932ce01",
        "01.00.010",
        "b2ad6494-c78d-11e6-9d9d-cec0c932ce01",
    ),
    (
        "b2ad66ce-c78d-11e6-9d9d-cec0c932ce01",
        "03.00.014",
        "b2ad66ce-c78d-11e6-9d9d-cec0c932ce01",
    ),
    (
        "b2ad6890-c78d-11e6-9d9d-cec0c932ce01",
        "01.00.010",
        "b2ad6890-c78d-11e6-9d9d-cec0c932ce01",
    ),
    (
        "b53ec18f-7377-4ad3-86eb-cc3f4f276b2b",
        "01.00.010",
        "b53ec18f-7377-4ad3-86eb-cc3f4f276b2b",
    ),
    (
        "b5c602c6-def3-11e6-bf01-fe55135034f3",
        "02.00.011",
        "b5c602c6-def3-11e6-bf01-fe55135034f3",
    ),
    (
        "b5c610fe-def3-11e6-bf01-fe55135034f3",
        "02.01.000",
        "b5c610fe-def3-11e6-bf01-fe55135034f3",
    ),
    (
        "b5c611c6-def3-11e6-bf01-fe55135034f3",
        "01.04.000",
        "b5c611c6-def3-11e6-bf01-fe55135034f3",
    ),
    (
        "b5c614d2-def3-11e6-bf01-fe55135034f3",
        "01.02.009",
        "b5c614d2-def3-11e6-bf01-fe55135034f3",
    ),
    (
        "b5c619fa-def3-11e6-bf01-fe55135034f3",
        "02.00.010",
        "b5c619fa-def3-11e6-bf01-fe55135034f3",
    ),
    (
        "b5c629d6-def3-11e6-bf01-fe55135034f3",
        "02.00.012",
        "b5c629d6-def3-11e6-bf01-fe55135034f3",
    ),
    (
        "b5c632be-def3-11e6-bf01-fe55135034f3",
        "01.00.011",
        "b5c632be-def3-11e6-bf01-fe55135034f3",
    ),
    (
        "dacd48b5-4da5-49aa-aff4-cd5f5495c037",
        "01.00.000",
        "dacd48b5-4da5-49aa-aff4-cd5f5495c037",
    ),
    (
        "fd530f00-9325-424a-92ef-aaac67922fd9",
        "01.00.000",
        "fd530f00-9325-424a-92ef-aaac67922fd9",
    ),
];

/// Raw versioned build fields passed by the Edge producer.
#[derive(Clone, Copy)]
pub struct PublicOwnerDraftBuildRequest<'a> {
    pub all_states: Option<bool>,
    pub process_states: Option<&'a str>,
    pub include_user_id: Option<Uuid>,
    pub include_user_state_codes: Option<&'a str>,
    pub include_user_unassigned_only: Option<bool>,
    pub include_user_review_free_only: Option<bool>,
    pub data_scope: Option<&'a str>,
    pub scope_manifest: Option<&'a Value>,
    pub scope_manifest_sha256: Option<&'a str>,
    pub lcia_method_factor_source: Option<&'a Value>,
    pub no_lcia: Option<bool>,
    pub requested_by: Option<Uuid>,
}

/// Canonical scope binding after all versioned request fields have been checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedPublicOwnerDraftScope {
    pub actor_user_id: Uuid,
    pub include_user_unassigned_only: bool,
    pub include_user_review_free_only: bool,
    pub scope_manifest: Value,
    pub scope_manifest_sha256: String,
    pub lcia_method_factor_source: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LcaMethodFactorSourceSnapshot {
    pub schema_version: String,
    pub source_kind: String,
    pub bundle_manifest_path: String,
    pub bundle_manifest_sha256: String,
    pub bundle_version: String,
    pub source_snapshot_sha256: String,
    pub method_manifest_sha256: String,
    pub factor_manifest_sha256: String,
    pub method_identity_manifest_sha256: String,
    pub method_count: u64,
}

/// Versioned binding. Older snapshots and diagnostics can include extra evidence fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LcaCalculationEvidence {
    pub schema_version: String,
    pub scope_manifest_sha256: String,
    pub lcia_method_factor_source: LcaMethodFactorSourceSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum LciaExchangeDirection {
    Input,
    Output,
}

impl LciaExchangeDirection {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Input => "Input",
            Self::Output => "Output",
        }
    }
    #[must_use]
    pub const fn signed_flow_direction(self) -> crate::signed_flow::SignedFlowDirection {
        match self {
            Self::Input => crate::signed_flow::SignedFlowDirection::Input,
            Self::Output => crate::signed_flow::SignedFlowDirection::Output,
        }
    }
}

#[must_use]
pub fn expected_scope_manifest(actor_user_id: Uuid) -> Value {
    serde_json::json!({
        "schema_version": SCOPE_MANIFEST_SCHEMA_VERSION,
        "scope": PUBLIC_PLUS_OWNER_DRAFT_SCOPE,
        "predicate_version": SCOPE_PREDICATE_VERSION,
        "actor": {
            "kind": "authenticated_user",
            "user_id": actor_user_id,
        },
        "applies_to": ["processes", "flows"],
        "predicate": {
            "operator": "or",
            "clauses": [
                {"state_code": {"eq": 100}},
                {
                    "operator": "and",
                    "clauses": [
                        {"user_id": {"eq": actor_user_id}},
                        {"state_code": {"eq": 0}},
                    ],
                },
            ],
        },
    })
}

#[must_use]
pub fn expected_legacy_scope_manifest(actor_user_id: Uuid) -> Value {
    serde_json::json!({
        "schema_version": LEGACY_SCOPE_MANIFEST_SCHEMA_VERSION,
        "scope": PUBLIC_PLUS_OWNER_DRAFT_SCOPE,
        "predicate_version": LEGACY_SCOPE_PREDICATE_VERSION,
        "actor": {
            "kind": "authenticated_user",
            "user_id": actor_user_id,
        },
        "applies_to": ["processes", "flows"],
        "owner_draft_collaboration_guards": {
            "processes": {"team_id": {"is": null}, "review_id": {"is": null}},
            "flows": {"team_id": {"is": null}, "review_id": {"is": null}},
        },
        "predicate": {
            "operator": "or",
            "clauses": [
                {"state_code": {"eq": 100}},
                {
                    "operator": "and",
                    "clauses": [
                        {"user_id": {"eq": actor_user_id}},
                        {"state_code": {"eq": 0}},
                    ],
                },
            ],
        },
    })
}

#[must_use]
pub fn method_factor_source_contract_fixture() -> Value {
    let bundle_manifest = reviewed_release_bundle_manifest()
        .expect("checked-in reviewed LCIA bundle manifest must remain valid");
    serde_json::json!({
        "schema_version": METHOD_SOURCE_REQUEST_SCHEMA_VERSION,
        "source_kind": "static_cache_bundle",
        "bundle_manifest_path": STATIC_CACHE_BUNDLE_MANIFEST_PATH,
        "bundle_manifest_sha256": RELEASE_BUNDLE_MANIFEST_SHA256,
        "bundle_manifest": bundle_manifest,
        "base_url_binding": "worker_trusted_configuration",
        "evidence_schema_version": METHOD_SOURCE_SNAPSHOT_SCHEMA_VERSION,
        "snapshot_binding": {
            "required": true,
            "hash_algorithm": "sha256",
            "required_fields": [
                "bundle_manifest_sha256",
                "bundle_version",
                "source_snapshot_sha256",
                "method_manifest_sha256",
                "factor_manifest_sha256",
                "method_identity_manifest_sha256",
                "method_count",
            ],
        },
    })
}

fn reviewed_release_bundle_manifest() -> anyhow::Result<Value> {
    if sha256_bytes(REVIEWED_RELEASE_BUNDLE_MANIFEST_JSON.as_bytes())
        != RELEASE_BUNDLE_MANIFEST_SHA256
    {
        return Err(anyhow::anyhow!(
            "checked-in reviewed LCIA bundle manifest raw SHA-256 drift"
        ));
    }
    let manifest: Value = serde_json::from_str(REVIEWED_RELEASE_BUNDLE_MANIFEST_JSON)?;
    if canonical_json_sha256(&manifest)? != RELEASE_BUNDLE_MANIFEST_CANONICAL_SHA256 {
        return Err(anyhow::anyhow!(
            "checked-in reviewed LCIA bundle manifest canonical SHA-256 drift"
        ));
    }
    Ok(manifest)
}

#[allow(clippy::too_many_lines)]
pub fn validate_method_factor_source_request(value: &Value) -> anyhow::Result<()> {
    let object = value
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("LCIA method/factor source must be an object"))?;
    let required_top_level = [
        "schema_version",
        "source_kind",
        "bundle_manifest_path",
        "bundle_manifest_sha256",
        "bundle_manifest",
        "base_url_binding",
        "evidence_schema_version",
        "snapshot_binding",
    ];
    if object.len() != required_top_level.len()
        || required_top_level
            .iter()
            .any(|field| !object.contains_key(*field))
    {
        return Err(anyhow::anyhow!(
            "LCIA method/factor source wrapper fields differ from request.v2"
        ));
    }
    let string = |field: &str| object.get(field).and_then(Value::as_str);
    if string("schema_version") != Some(METHOD_SOURCE_REQUEST_SCHEMA_VERSION)
        || string("source_kind") != Some("static_cache_bundle")
        || string("bundle_manifest_path") != Some(STATIC_CACHE_BUNDLE_MANIFEST_PATH)
        || string("base_url_binding") != Some("worker_trusted_configuration")
        || string("evidence_schema_version") != Some(METHOD_SOURCE_SNAPSHOT_SCHEMA_VERSION)
    {
        return Err(anyhow::anyhow!(
            "LCIA method/factor source wrapper values differ from request.v2"
        ));
    }
    normalize_sha256(
        string("bundle_manifest_sha256")
            .ok_or_else(|| anyhow::anyhow!("LCIA bundle manifest SHA-256 is missing"))?,
    )?;
    let expected_snapshot_binding = serde_json::json!({
        "required": true,
        "hash_algorithm": "sha256",
        "required_fields": [
            "bundle_manifest_sha256",
            "bundle_version",
            "source_snapshot_sha256",
            "method_manifest_sha256",
            "factor_manifest_sha256",
            "method_identity_manifest_sha256",
            "method_count",
        ],
    });
    if object.get("snapshot_binding") != Some(&expected_snapshot_binding) {
        return Err(anyhow::anyhow!("LCIA snapshot binding contract drift"));
    }

    let manifest_value = object
        .get("bundle_manifest")
        .ok_or_else(|| anyhow::anyhow!("LCIA bundle manifest is missing"))?;
    let manifest = manifest_value
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("LCIA bundle manifest must be an object"))?;
    if canonical_json_sha256(manifest_value)? != RELEASE_BUNDLE_MANIFEST_CANONICAL_SHA256 {
        return Err(anyhow::anyhow!(
            "LCIA bundle_manifest must embed the complete reviewed release manifest"
        ));
    }
    let manifest_string = |field: &str| manifest.get(field).and_then(Value::as_str);
    if manifest_string("schema_version") != Some(STATIC_CACHE_BUNDLE_SCHEMA_VERSION)
        || manifest_string("source_kind") != Some("static_cache_bundle")
        || manifest_string("bundle_version").is_none_or(str::is_empty)
    {
        return Err(anyhow::anyhow!(
            "LCIA static cache bundle identity is invalid"
        ));
    }
    for field in [
        "source_snapshot_sha256",
        "method_manifest_sha256",
        "factor_manifest_sha256",
        "method_identity_manifest_sha256",
    ] {
        normalize_sha256(
            manifest_string(field)
                .ok_or_else(|| anyhow::anyhow!("LCIA bundle manifest missing {field}"))?,
        )?;
    }
    let methods = manifest
        .get("methods")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("LCIA bundle manifest methods must be an array"))?;
    let release_hashes_match = string("bundle_manifest_sha256")
        == Some(RELEASE_BUNDLE_MANIFEST_SHA256)
        && manifest_string("bundle_version") == Some(RELEASE_BUNDLE_VERSION)
        && manifest_string("source_snapshot_sha256") == Some(RELEASE_SOURCE_SNAPSHOT_SHA256)
        && manifest_string("method_manifest_sha256") == Some(RELEASE_METHOD_MANIFEST_SHA256)
        && manifest_string("factor_manifest_sha256") == Some(RELEASE_FACTOR_MANIFEST_SHA256)
        && manifest_string("method_identity_manifest_sha256")
            == Some(RELEASE_METHOD_IDENTITY_MANIFEST_SHA256)
        && u64::try_from(methods.len()) == Ok(RELEASE_METHOD_COUNT);
    if !release_hashes_match {
        return Err(anyhow::anyhow!(
            "LCIA method/factor source differs from the reviewed release bundle"
        ));
    }
    let mut identity_projection = methods
        .iter()
        .map(|method| {
            serde_json::json!({
                "method_id": method.get("method_id"),
                "method_version": method.get("method_version"),
                "artifact_locator_id": method.get("artifact_locator_id"),
            })
        })
        .collect::<Vec<_>>();
    identity_projection.sort_by_key(|identity| {
        (
            identity["method_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            identity["method_version"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        )
    });
    if canonical_json_sha256(&Value::Array(identity_projection))?
        != RELEASE_METHOD_IDENTITY_MANIFEST_SHA256
    {
        return Err(anyhow::anyhow!(
            "LCIA method/factor source method identities differ from the reviewed release"
        ));
    }
    Ok(())
}

/// Validates the versioned producer contract without changing legacy manifest semantics.
pub fn validate_public_owner_draft_build_request(
    request: PublicOwnerDraftBuildRequest<'_>,
) -> anyhow::Result<ValidatedPublicOwnerDraftScope> {
    if request.data_scope != Some(PUBLIC_PLUS_OWNER_DRAFT_SCOPE) {
        return Err(anyhow::anyhow!(
            "v2 build requires data_scope={PUBLIC_PLUS_OWNER_DRAFT_SCOPE}"
        ));
    }
    if request.all_states != Some(false) {
        return Err(anyhow::anyhow!("v2 build requires all_states=false"));
    }
    if parse_integer_list(request.process_states)? != vec![100] {
        return Err(anyhow::anyhow!(
            "v2 build requires process_states exactly 100"
        ));
    }
    if parse_integer_list(request.include_user_state_codes)? != vec![0] {
        return Err(anyhow::anyhow!(
            "v2 build requires include_user_state_codes exactly 0"
        ));
    }
    if request.no_lcia != Some(false) {
        return Err(anyhow::anyhow!("v2 build requires no_lcia=false"));
    }

    let actor_user_id = request
        .include_user_id
        .ok_or_else(|| anyhow::anyhow!("v2 build requires include_user_id"))?;
    if request.requested_by != Some(actor_user_id) {
        return Err(anyhow::anyhow!(
            "v2 build actor differs from authenticated requested_by"
        ));
    }

    let actual_manifest = request
        .scope_manifest
        .ok_or_else(|| anyhow::anyhow!("v2 build requires scope_manifest"))?;
    let (expected_manifest, include_user_unassigned_only, include_user_review_free_only) =
        match actual_manifest
            .get("schema_version")
            .and_then(Value::as_str)
        {
            Some(SCOPE_MANIFEST_SCHEMA_VERSION) => {
                if request.include_user_unassigned_only == Some(true)
                    || request.include_user_review_free_only == Some(true)
                {
                    return Err(anyhow::anyhow!(
                        "v2 scope manifest does not permit team_id/review_id owner-draft guards"
                    ));
                }
                (expected_scope_manifest(actor_user_id), false, false)
            }
            Some(LEGACY_SCOPE_MANIFEST_SCHEMA_VERSION) => {
                if request.include_user_unassigned_only != Some(true)
                    || request.include_user_review_free_only != Some(true)
                {
                    return Err(anyhow::anyhow!(
                        "legacy v1 scope manifest requires team_id/review_id null guards"
                    ));
                }
                (expected_legacy_scope_manifest(actor_user_id), true, true)
            }
            _ => return Err(anyhow::anyhow!("unsupported scope_manifest schema version")),
        };
    if actual_manifest != &expected_manifest {
        return Err(anyhow::anyhow!(
            "v2 build scope_manifest differs from the frozen predicate"
        ));
    }
    let expected_manifest_sha256 = canonical_json_sha256(&expected_manifest)?;
    let actual_manifest_sha256 = normalize_sha256(
        request
            .scope_manifest_sha256
            .ok_or_else(|| anyhow::anyhow!("v2 build requires scope_manifest_sha256"))?,
    )?;
    if actual_manifest_sha256 != expected_manifest_sha256 {
        return Err(anyhow::anyhow!("v2 build scope_manifest hash drift"));
    }

    let method_source = request
        .lcia_method_factor_source
        .ok_or_else(|| anyhow::anyhow!("v2 build requires LCIA method/factor source"))?;
    validate_method_factor_source_request(method_source)?;
    Ok(ValidatedPublicOwnerDraftScope {
        actor_user_id,
        include_user_unassigned_only,
        include_user_review_free_only,
        scope_manifest: expected_manifest,
        scope_manifest_sha256: expected_manifest_sha256,
        lcia_method_factor_source: method_source.clone(),
    })
}

pub fn validate_calculation_evidence(evidence: &LcaCalculationEvidence) -> anyhow::Result<()> {
    if evidence.schema_version != CALCULATION_EVIDENCE_SCHEMA_VERSION {
        return Err(anyhow::anyhow!("calculation evidence schema mismatch"));
    }
    normalize_sha256(&evidence.scope_manifest_sha256)?;
    let source = &evidence.lcia_method_factor_source;
    if source.schema_version != METHOD_SOURCE_SNAPSHOT_SCHEMA_VERSION
        || source.source_kind != "static_cache_bundle"
        || source.bundle_manifest_path != STATIC_CACHE_BUNDLE_MANIFEST_PATH
        || source.bundle_version != RELEASE_BUNDLE_VERSION
        || source.bundle_manifest_sha256 != RELEASE_BUNDLE_MANIFEST_SHA256
        || source.source_snapshot_sha256 != RELEASE_SOURCE_SNAPSHOT_SHA256
        || source.method_manifest_sha256 != RELEASE_METHOD_MANIFEST_SHA256
        || source.factor_manifest_sha256 != RELEASE_FACTOR_MANIFEST_SHA256
        || source.method_identity_manifest_sha256 != RELEASE_METHOD_IDENTITY_MANIFEST_SHA256
        || source.method_count != RELEASE_METHOD_COUNT
    {
        return Err(anyhow::anyhow!(
            "LCIA method/factor source snapshot invalid"
        ));
    }
    normalize_sha256(&source.source_snapshot_sha256)?;
    normalize_sha256(&source.method_manifest_sha256)?;
    normalize_sha256(&source.factor_manifest_sha256)?;
    normalize_sha256(&source.bundle_manifest_sha256)?;
    normalize_sha256(&source.method_identity_manifest_sha256)?;

    Ok(())
}

/// Enforces exact solve binding and prevents scoped snapshots from falling back to v1.
pub fn validate_calculation_evidence_binding(
    snapshot_evidence: Option<&LcaCalculationEvidence>,
    request_binding: Option<&LcaCalculationEvidence>,
) -> anyhow::Result<Option<LcaCalculationEvidence>> {
    match (snapshot_evidence, request_binding) {
        (None, None) => Ok(None),
        (None, Some(_)) => Err(anyhow::anyhow!(
            "calculation evidence binding supplied for an unbound snapshot"
        )),
        (Some(_), None) => Err(anyhow::anyhow!(
            "scoped snapshot requires calculation_evidence_binding; v1 downgrade rejected"
        )),
        (Some(snapshot), Some(binding)) => {
            validate_calculation_evidence(snapshot)?;
            validate_calculation_evidence(binding)?;
            if snapshot != binding {
                return Err(anyhow::anyhow!(
                    "calculation evidence binding differs from snapshot evidence"
                ));
            }
            Ok(Some(snapshot.clone()))
        }
    }
}

pub fn canonical_json_sha256(value: &Value) -> anyhow::Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(canonical_json_bytes(value)?);
    Ok(hex::encode(hasher.finalize()))
}

pub fn canonical_json_bytes(value: &Value) -> anyhow::Result<Vec<u8>> {
    Ok(serde_json::to_vec(&sorted_json(value))?)
}

#[must_use]
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn parse_integer_list(value: Option<&str>) -> anyhow::Result<Vec<i32>> {
    let value = value.ok_or_else(|| anyhow::anyhow!("missing integer list"))?;
    let mut values = value
        .split(',')
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::parse::<i32>)
        .collect::<Result<Vec<_>, _>>()?;
    values.sort_unstable();
    values.dedup();
    Ok(values)
}

fn normalize_sha256(value: &str) -> anyhow::Result<String> {
    let value = value.trim().to_ascii_lowercase();
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(anyhow::anyhow!("invalid sha256 value"));
    }
    Ok(value)
}

fn sorted_json(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(sorted_json).collect()),
        Value::Object(map) => {
            let mut entries = map.iter().collect::<Vec<_>>();
            entries.sort_by_key(|(key, _)| *key);
            Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key.clone(), sorted_json(value)))
                    .collect::<Map<_, _>>(),
            )
        }
        _ => value.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_build_values(actor: Uuid) -> (Value, String, Value) {
        let manifest = expected_scope_manifest(actor);
        let manifest_hash = canonical_json_sha256(&manifest).expect("manifest hash");
        (
            manifest,
            manifest_hash,
            method_factor_source_contract_fixture(),
        )
    }

    #[test]
    fn validates_exact_public_owner_draft_build_contract() {
        let actor = Uuid::new_v4();
        let (manifest, hash, method_source) = valid_build_values(actor);
        let validated = validate_public_owner_draft_build_request(PublicOwnerDraftBuildRequest {
            all_states: Some(false),
            process_states: Some("100"),
            include_user_id: Some(actor),
            include_user_state_codes: Some("0"),
            include_user_unassigned_only: None,
            include_user_review_free_only: None,
            data_scope: Some(PUBLIC_PLUS_OWNER_DRAFT_SCOPE),
            scope_manifest: Some(&manifest),
            scope_manifest_sha256: Some(&hash),
            lcia_method_factor_source: Some(&method_source),
            no_lcia: Some(false),
            requested_by: Some(actor),
        })
        .expect("valid v2 contract");
        assert_eq!(validated.actor_user_id, actor);
        assert!(!validated.include_user_unassigned_only);
        assert!(!validated.include_user_review_free_only);
        assert_eq!(validated.scope_manifest_sha256, hash);
    }

    #[test]
    fn accepts_legacy_guarded_scope_without_reinterpreting_its_hash() {
        let actor = Uuid::new_v4();
        let manifest = expected_legacy_scope_manifest(actor);
        let hash = canonical_json_sha256(&manifest).expect("manifest hash");
        let method_source = method_factor_source_contract_fixture();
        let validated = validate_public_owner_draft_build_request(PublicOwnerDraftBuildRequest {
            all_states: Some(false),
            process_states: Some("100"),
            include_user_id: Some(actor),
            include_user_state_codes: Some("0"),
            include_user_unassigned_only: Some(true),
            include_user_review_free_only: Some(true),
            data_scope: Some(PUBLIC_PLUS_OWNER_DRAFT_SCOPE),
            scope_manifest: Some(&manifest),
            scope_manifest_sha256: Some(&hash),
            lcia_method_factor_source: Some(&method_source),
            no_lcia: Some(false),
            requested_by: Some(actor),
        })
        .expect("legacy v1 scope remains readable");
        assert!(validated.include_user_unassigned_only);
        assert!(validated.include_user_review_free_only);
        assert_eq!(validated.scope_manifest_sha256, hash);
    }

    #[test]
    fn scope_hash_matches_edge_canonical_json_implementation() {
        let actor = Uuid::parse_str("dab05739-1a42-421b-8170-3b77146d1d64").expect("actor");
        assert_eq!(
            canonical_json_sha256(&expected_scope_manifest(actor)).expect("scope hash"),
            "40bf56e121cfd1dd82cf55cf429609fc5d481d08a20364fe7625de0698e789a3"
        );
    }

    #[test]
    fn release_method_identity_projection_matches_pinned_digest() {
        let identities = RELEASE_METHOD_IDENTITIES
            .iter()
            .map(|(method_id, method_version, artifact_locator_id)| {
                serde_json::json!({
                    "method_id": method_id,
                    "method_version": method_version,
                    "artifact_locator_id": artifact_locator_id,
                })
            })
            .collect::<Vec<_>>();
        assert_eq!(
            canonical_json_sha256(&Value::Array(identities)).expect("identity hash"),
            RELEASE_METHOD_IDENTITY_MANIFEST_SHA256
        );
    }

    #[test]
    fn reviewed_release_request_fixture_embeds_the_complete_manifest() {
        let source = method_factor_source_contract_fixture();
        let manifest = source
            .get("bundle_manifest")
            .expect("embedded bundle manifest");
        assert_eq!(
            sha256_bytes(REVIEWED_RELEASE_BUNDLE_MANIFEST_JSON.as_bytes()),
            RELEASE_BUNDLE_MANIFEST_SHA256
        );
        assert_eq!(
            canonical_json_sha256(manifest).expect("canonical manifest hash"),
            RELEASE_BUNDLE_MANIFEST_CANONICAL_SHA256
        );
        assert!(manifest.get("files").is_some());
        assert!(manifest.get("source_snapshot_hash_input").is_some());
        assert!(manifest.get("identity_aliases").is_some());
        assert!(manifest.get("factor_index_summary").is_some());
        validate_method_factor_source_request(&source).expect("full reviewed request");
    }

    #[test]
    fn rejects_reviewed_manifest_metadata_drift_before_execution() {
        let mut source = method_factor_source_contract_fixture();
        let current_size = source["bundle_manifest"]["files"]["list"]["byte_size"]
            .as_u64()
            .expect("list byte_size");
        source["bundle_manifest"]["files"]["list"]["byte_size"] = Value::from(current_size + 1);
        let error = validate_method_factor_source_request(&source)
            .expect_err("manifest metadata drift must fail during request validation");
        assert!(
            error
                .to_string()
                .contains("complete reviewed release manifest")
        );
    }

    #[test]
    fn rejects_actor_state_and_manifest_drift() {
        let actor = Uuid::new_v4();
        let (manifest, hash, method_source) = valid_build_values(actor);
        let other = Uuid::new_v4();
        let error = validate_public_owner_draft_build_request(PublicOwnerDraftBuildRequest {
            all_states: Some(false),
            process_states: Some("100,101"),
            include_user_id: Some(actor),
            include_user_state_codes: Some("0"),
            include_user_unassigned_only: Some(true),
            include_user_review_free_only: Some(true),
            data_scope: Some(PUBLIC_PLUS_OWNER_DRAFT_SCOPE),
            scope_manifest: Some(&manifest),
            scope_manifest_sha256: Some(&hash),
            lcia_method_factor_source: Some(&method_source),
            no_lcia: Some(false),
            requested_by: Some(other),
        })
        .expect_err("drift must fail");
        assert!(error.to_string().contains("process_states"));
    }

    #[test]
    fn legacy_evidence_is_ignored_on_read_and_omitted_on_write() {
        let expected = complete_evidence("a".repeat(64));
        let mut legacy = serde_json::to_value(&expected).unwrap();
        legacy["lcia_factor_coverage"] = serde_json::json!({"counts": {"invalid": 1}});
        let restored: LcaCalculationEvidence = serde_json::from_value(legacy).unwrap();
        validate_calculation_evidence(&restored).unwrap();
        validate_calculation_evidence_binding(Some(&restored), Some(&expected)).unwrap();
        assert_eq!(
            serde_json::to_value(restored).unwrap(),
            serde_json::json!({
                "schema_version": CALCULATION_EVIDENCE_SCHEMA_VERSION,
                "scope_manifest_sha256": expected.scope_manifest_sha256,
                "lcia_method_factor_source": expected.lcia_method_factor_source,
            }),
        );
    }

    fn complete_evidence(scope_hash: String) -> LcaCalculationEvidence {
        LcaCalculationEvidence {
            schema_version: CALCULATION_EVIDENCE_SCHEMA_VERSION.to_owned(),
            scope_manifest_sha256: scope_hash,
            lcia_method_factor_source: LcaMethodFactorSourceSnapshot {
                schema_version: METHOD_SOURCE_SNAPSHOT_SCHEMA_VERSION.to_owned(),
                source_kind: "static_cache_bundle".to_owned(),
                bundle_manifest_path: STATIC_CACHE_BUNDLE_MANIFEST_PATH.to_owned(),
                bundle_manifest_sha256: RELEASE_BUNDLE_MANIFEST_SHA256.to_owned(),
                bundle_version: RELEASE_BUNDLE_VERSION.to_owned(),
                source_snapshot_sha256: RELEASE_SOURCE_SNAPSHOT_SHA256.to_owned(),
                method_manifest_sha256: RELEASE_METHOD_MANIFEST_SHA256.to_owned(),
                factor_manifest_sha256: RELEASE_FACTOR_MANIFEST_SHA256.to_owned(),
                method_identity_manifest_sha256: RELEASE_METHOD_IDENTITY_MANIFEST_SHA256.to_owned(),
                method_count: RELEASE_METHOD_COUNT,
            },
        }
    }

    #[test]
    fn solve_binding_rejects_downgrade_and_source_drift() {
        let evidence = complete_evidence("d".repeat(64));
        validate_calculation_evidence_binding(Some(&evidence), Some(&evidence))
            .expect("exact binding");
        assert!(validate_calculation_evidence_binding(Some(&evidence), None).is_err());

        let mut drift = evidence.clone();
        drift.lcia_method_factor_source.factor_manifest_sha256 = "e".repeat(64);
        assert!(validate_calculation_evidence_binding(Some(&evidence), Some(&drift)).is_err());
    }

    #[test]
    fn rejects_invalid_schema_and_scope_or_bundle_drift() {
        let evidence = complete_evidence("a".repeat(64));
        let mut other = complete_evidence("b".repeat(64));
        assert!(validate_calculation_evidence_binding(Some(&evidence), Some(&other)).is_err());
        other.scope_manifest_sha256 = "invalid".into();
        assert!(validate_calculation_evidence(&other).is_err());
        let mut drift = evidence.clone();
        drift.schema_version = "unknown".into();
        assert!(validate_calculation_evidence(&drift).is_err());
        let mut drift = evidence;
        drift.lcia_method_factor_source.bundle_version = "unknown".into();
        assert!(validate_calculation_evidence(&drift).is_err());
    }
}
