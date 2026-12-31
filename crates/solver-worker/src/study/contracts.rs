//! Study v1 compiler-owned formats. None of these records attests authorization.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const SOURCE_SCHEMA: &str = "lca.study-source.v1";
pub const INPUT_SCHEMA: &str = "lca.study-prepared-input.v1";
pub const RESULT_SCHEMA: &str = "lca.study-result.v1";
pub const PROFILE: &str = "lca.study-explicit-v1";
pub const COMPILER: &str = "study.compiler.v1";
pub const MAX_FUNCTIONAL_UNIT_AMOUNT: f64 = 1e12;

macro_rules! record {
    ($name:ident {$($field:ident: $kind:ty),* $(,)?}) => {
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        pub struct $name { $(pub $field: $kind),* }
    };
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatasetRef {
    pub id: String,
    pub version: String,
}
record!(Document {
    kind: String,
    identity: DatasetRef,
    state_code: i32,
    owner_actor_id: Option<String>,
    sha256: String,
    json: String
});
record!(Port {
    instance_id: String,
    exchange_id: String
});
record!(Cutoff {
    port: Port,
    reason: String
});
record!(AmountOverride {
    path: String,
    value: f64
});
record!(FunctionalUnit {
    amount: String,
    unit: String,
    reference_flow_id: String
});
record!(Assumption {
    id: String,
    statement: String,
    evidence_ref: String
});
record!(MethodRef {
    r#type: String,
    dataset_type: String,
    id: String,
    version: String
});
record!(Definition { goal: String, functional_unit: FunctionalUnit, system_boundary: String, method_refs: Vec<MethodRef>, assumptions: Vec<Assumption> });
record!(StudyBinding {
    study_revision_id: String,
    study_revision_content_hash: String,
    definition: Definition
});
record!(CalculationRef {
    kind: String,
    schema: String,
    sha256: String
});
record!(SourceInput {
    schema_version: String, origin: DatasetRef, actor_id: Option<String>, documents: Vec<Document>, method_refs: Vec<DatasetRef>,
    cutoffs: Vec<Cutoff>, overrides: Vec<AmountOverride>, study_binding: Option<StudyBinding>, quality_findings: Vec<String>
});
record!(Exchange {
    id: String, flow: DatasetRef, direction: String, amount: f64, kind: String, unit: String,
    unit_identity: Vec<DatasetRef>, allocations: Option<Value>
});
record!(Instance { id: String, process: DatasetRef, reference_exchange_id: String, exchanges: Vec<Exchange> });
record!(Connection {
    supplier: Port,
    consumer: Port
});
record!(SourceIdentity {
    kind: String,
    identity: DatasetRef,
    state_code: i32,
    sha256: String
});
record!(NormalizedModel {
    schema_version: String, origin: DatasetRef, reference: Port, instances: Vec<Instance>, connections: Vec<Connection>,
    cutoffs: Vec<Cutoff>, overrides: Vec<AmountOverride>, source_documents: Vec<SourceIdentity>, quality_findings: Vec<String>
});
record!(View {
    port: Port,
    flow: DatasetRef,
    unit: String,
    pivot: f64
});
record!(InventoryAxis {
    flow: DatasetRef,
    direction: String,
    unit: String
});
record!(MethodAxis {
    id: String,
    version: String,
    unit: String
});
record!(CoverageGap {
    method: DatasetRef,
    inventory_index: usize
});
record!(UnmatchedElementaryFlow {
    flow_id: String,
    flow_version: String,
    direction: String,
    amount: f64
});
#[derive(Debug, Default)]
enum OptionalField<T> {
    #[default]
    Absent,
    Present(T),
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for OptionalField<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self::Present)
    }
}

impl<T> OptionalField<T> {
    fn into_option(self) -> Option<T> {
        match self {
            Self::Absent => None,
            Self::Present(value) => Some(value),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawMethodMappingEvidence {
    method_id: String,
    method_version: String,
    characterized_flow_count: usize,
    explicit_zero_flow_count: usize,
    unmatched_flow_count: usize,
    unmatched_flows: Vec<UnmatchedElementaryFlow>,
    #[serde(default)]
    not_applicable_canonical_flow_count: OptionalField<usize>,
    #[serde(default)]
    unmapped_foreign_flow_count: OptionalField<usize>,
    #[serde(default)]
    unmapped_foreign_flows: OptionalField<Vec<UnmatchedElementaryFlow>>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", try_from = "RawMethodMappingEvidence")]
pub struct MethodMappingEvidence {
    pub method_id: String,
    pub method_version: String,
    pub characterized_flow_count: usize,
    pub explicit_zero_flow_count: usize,
    pub unmatched_flow_count: usize,
    pub unmatched_flows: Vec<UnmatchedElementaryFlow>,
    pub not_applicable_canonical_flow_count: Option<usize>,
    pub unmapped_foreign_flow_count: Option<usize>,
    pub unmapped_foreign_flows: Option<Vec<UnmatchedElementaryFlow>>,
}

impl MethodMappingEvidence {
    pub fn validate(&self) -> Result<(), String> {
        if self.unmatched_flows.len() != self.unmatched_flow_count {
            return Err(format!(
                "study_mapping_evidence_unmatched_count_mismatch: {} vs {}",
                self.unmatched_flows.len(),
                self.unmatched_flow_count
            ));
        }
        let mut unmatched_by_identity: BTreeMap<(&str, &str, &str), u64> = BTreeMap::new();
        for entry in &self.unmatched_flows {
            if !entry.amount.is_finite() || entry.amount == 0.0 {
                return Err(format!(
                    "study_mapping_evidence_invalid_amount: {}@{}:{}",
                    entry.flow_id, entry.flow_version, entry.direction
                ));
            }
            let identity = (
                entry.flow_id.as_str(),
                entry.flow_version.as_str(),
                entry.direction.as_str(),
            );
            if unmatched_by_identity
                .insert(identity, entry.amount.to_bits())
                .is_some()
            {
                return Err(format!(
                    "study_mapping_evidence_duplicate_unmatched_flow: {}@{}:{}",
                    entry.flow_id, entry.flow_version, entry.direction
                ));
            }
        }
        match (
            self.not_applicable_canonical_flow_count,
            self.unmapped_foreign_flow_count,
            self.unmapped_foreign_flows.as_ref(),
        ) {
            (None, None, None) => {}
            (Some(not_applicable), Some(foreign), Some(foreign_flows)) => {
                if not_applicable.checked_add(foreign) != Some(self.unmatched_flow_count) {
                    return Err(format!(
                        "study_mapping_evidence_canonical_split_mismatch: {not_applicable} + {foreign} != {}",
                        self.unmatched_flow_count
                    ));
                }
                if foreign_flows.len() != foreign {
                    return Err(format!(
                        "study_mapping_evidence_foreign_count_mismatch: {} vs {foreign}",
                        foreign_flows.len()
                    ));
                }
                let mut seen_foreign = std::collections::BTreeSet::new();
                for entry in foreign_flows {
                    let identity = (
                        entry.flow_id.as_str(),
                        entry.flow_version.as_str(),
                        entry.direction.as_str(),
                    );
                    if !seen_foreign.insert(identity) {
                        return Err(format!(
                            "study_mapping_evidence_duplicate_foreign_flow: {}@{}:{}",
                            entry.flow_id, entry.flow_version, entry.direction
                        ));
                    }
                    let Some(&expected_bits) = unmatched_by_identity.get(&identity) else {
                        return Err(format!(
                            "study_mapping_evidence_foreign_not_in_unmatched: {}@{}",
                            entry.flow_id, entry.flow_version
                        ));
                    };
                    if expected_bits != entry.amount.to_bits() {
                        return Err(format!(
                            "study_mapping_evidence_foreign_amount_mismatch: {}@{}",
                            entry.flow_id, entry.flow_version
                        ));
                    }
                }
            }
            _ => {
                return Err("study_mapping_evidence_partial_canonical_split".into());
            }
        }
        Ok(())
    }
}

impl Serialize for MethodMappingEvidence {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct SerializedMethodMappingEvidence<'a> {
            method_id: &'a str,
            method_version: &'a str,
            characterized_flow_count: usize,
            explicit_zero_flow_count: usize,
            unmatched_flow_count: usize,
            unmatched_flows: &'a [UnmatchedElementaryFlow],
            #[serde(skip_serializing_if = "Option::is_none")]
            not_applicable_canonical_flow_count: Option<usize>,
            #[serde(skip_serializing_if = "Option::is_none")]
            unmapped_foreign_flow_count: Option<usize>,
            #[serde(skip_serializing_if = "Option::is_none")]
            unmapped_foreign_flows: Option<&'a [UnmatchedElementaryFlow]>,
        }
        self.validate().map_err(serde::ser::Error::custom)?;
        SerializedMethodMappingEvidence {
            method_id: &self.method_id,
            method_version: &self.method_version,
            characterized_flow_count: self.characterized_flow_count,
            explicit_zero_flow_count: self.explicit_zero_flow_count,
            unmatched_flow_count: self.unmatched_flow_count,
            unmatched_flows: &self.unmatched_flows,
            not_applicable_canonical_flow_count: self.not_applicable_canonical_flow_count,
            unmapped_foreign_flow_count: self.unmapped_foreign_flow_count,
            unmapped_foreign_flows: self.unmapped_foreign_flows.as_deref(),
        }
        .serialize(serializer)
    }
}

impl TryFrom<RawMethodMappingEvidence> for MethodMappingEvidence {
    type Error = String;

    fn try_from(raw: RawMethodMappingEvidence) -> Result<Self, Self::Error> {
        let evidence = Self {
            method_id: raw.method_id,
            method_version: raw.method_version,
            characterized_flow_count: raw.characterized_flow_count,
            explicit_zero_flow_count: raw.explicit_zero_flow_count,
            unmatched_flow_count: raw.unmatched_flow_count,
            unmatched_flows: raw.unmatched_flows,
            not_applicable_canonical_flow_count: raw
                .not_applicable_canonical_flow_count
                .into_option(),
            unmapped_foreign_flow_count: raw.unmapped_foreign_flow_count.into_option(),
            unmapped_foreign_flows: raw.unmapped_foreign_flows.into_option(),
        };
        evidence.validate()?;
        Ok(evidence)
    }
}
record!(NumericInput { views: Vec<View>, inventory_axes: Vec<InventoryAxis>, method_axes: Vec<MethodAxis>, reference: View, a: Vec<Vec<f64>>, b: Vec<Vec<f64>>, c: Vec<Vec<f64>>, y: Vec<f64> });
record!(Bounds {
    max_source_bytes: usize,
    max_documents: usize,
    max_instances: usize,
    max_views: usize,
    max_exchanges: usize,
    max_methods: usize,
    max_nonzeros: usize,
    max_dense_cells: usize,
    max_artifact_bytes: usize,
    max_elapsed_millis: u64,
    max_functional_unit_amount: f64,
    max_owned_bytes: usize
});
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawPreparedInput {
    schema_version: String,
    profile_id: String,
    compiler_version: String,
    calculation_contract_ref: CalculationRef,
    source_hash: String,
    model_hash: String,
    input_hash: Option<String>,
    study_binding: Option<StudyBinding>,
    model: NormalizedModel,
    numeric: NumericInput,
    coverage: Vec<CoverageGap>,
    #[serde(default)]
    unmatched_factor_columns: OptionalField<Vec<Vec<usize>>>,
    #[serde(default)]
    canonical_catalog_verified: OptionalField<bool>,
    #[serde(default)]
    canonical_catalog_columns: OptionalField<Vec<usize>>,
    method_source_hash: String,
    limits: Bounds,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", try_from = "RawPreparedInput")]
pub struct PreparedInput {
    pub schema_version: String,
    pub profile_id: String,
    pub compiler_version: String,
    pub calculation_contract_ref: CalculationRef,
    pub source_hash: String,
    pub model_hash: String,
    pub input_hash: Option<String>,
    pub study_binding: Option<StudyBinding>,
    pub model: NormalizedModel,
    pub numeric: NumericInput,
    pub coverage: Vec<CoverageGap>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmatched_factor_columns: Vec<Vec<usize>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub canonical_catalog_verified: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub canonical_catalog_columns: Vec<usize>,
    pub method_source_hash: String,
    pub limits: Bounds,
    #[serde(skip)]
    pub(super) canonical_catalog_attestation: Option<String>,
}

impl TryFrom<RawPreparedInput> for PreparedInput {
    type Error = String;

    fn try_from(raw: RawPreparedInput) -> Result<Self, Self::Error> {
        let is_local = raw.profile_id == super::local::PROFILE;
        if !is_local
            && (matches!(raw.unmatched_factor_columns, OptionalField::Present(_))
                || matches!(raw.canonical_catalog_verified, OptionalField::Present(_))
                || matches!(raw.canonical_catalog_columns, OptionalField::Present(_)))
        {
            return Err("study_hosted_local_fields_forbidden".into());
        }
        let unmatched_factor_columns = raw
            .unmatched_factor_columns
            .into_option()
            .unwrap_or_default();
        let canonical_catalog_verified = raw
            .canonical_catalog_verified
            .into_option()
            .unwrap_or(false);
        let canonical_catalog_columns = raw
            .canonical_catalog_columns
            .into_option()
            .unwrap_or_default();
        if !canonical_catalog_verified && !canonical_catalog_columns.is_empty() {
            return Err("study_execution_contract".into());
        }
        Ok(Self {
            schema_version: raw.schema_version,
            profile_id: raw.profile_id,
            compiler_version: raw.compiler_version,
            calculation_contract_ref: raw.calculation_contract_ref,
            source_hash: raw.source_hash,
            model_hash: raw.model_hash,
            input_hash: raw.input_hash,
            study_binding: raw.study_binding,
            model: raw.model,
            numeric: raw.numeric,
            coverage: raw.coverage,
            unmatched_factor_columns,
            canonical_catalog_verified,
            canonical_catalog_columns,
            method_source_hash: raw.method_source_hash,
            limits: raw.limits,
            canonical_catalog_attestation: None,
        })
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StudyResult {
    pub schema_version: String,
    pub profile_id: String,
    pub compiler_version: String,
    pub calculation_contract_ref: CalculationRef,
    pub model_hash: String,
    pub input_hash: Option<String>,
    pub prepared_artifact_sha256: String,
    pub x: Vec<f64>,
    pub g: Vec<f64>,
    pub h: Vec<f64>,
    pub coverage: Vec<CoverageGap>,
    pub quality_findings: Vec<String>,
    pub max_residual: f64,
    pub elapsed_millis: u64,
    pub business_pilot_qualified: bool,
    pub complete_lcia_scores: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub method_mapping_evidence: Vec<MethodMappingEvidence>,
}
impl Default for Bounds {
    fn default() -> Self {
        Self {
            max_source_bytes: 4 * 1024 * 1024,
            max_documents: 512,
            max_instances: 64,
            max_views: 128,
            max_exchanges: 4096,
            max_methods: 25,
            max_nonzeros: 32_768,
            max_dense_cells: 131_072,
            max_artifact_bytes: 4 * 1024 * 1024,
            max_elapsed_millis: 30_000,
            max_functional_unit_amount: MAX_FUNCTIONAL_UNIT_AMOUNT,
            max_owned_bytes: 256 * 1024 * 1024,
        }
    }
}

impl Bounds {
    pub(super) fn validate(&self) -> anyhow::Result<()> {
        let cap = Self::default();
        for (value, maximum) in [
            (self.max_source_bytes, cap.max_source_bytes),
            (self.max_documents, cap.max_documents),
            (self.max_instances, cap.max_instances),
            (self.max_views, cap.max_views),
            (self.max_exchanges, cap.max_exchanges),
            (self.max_methods, cap.max_methods),
            (self.max_nonzeros, cap.max_nonzeros),
            (self.max_dense_cells, cap.max_dense_cells),
            (self.max_artifact_bytes, cap.max_artifact_bytes),
            (self.max_owned_bytes, cap.max_owned_bytes),
        ] {
            anyhow::ensure!(
                value > 0 && value <= maximum,
                "study_unqualified_resource_bounds"
            );
        }
        anyhow::ensure!(
            self.max_elapsed_millis > 0
                && self.max_elapsed_millis <= cap.max_elapsed_millis
                && self.max_functional_unit_amount.is_finite()
                && self.max_functional_unit_amount > 0.0
                && self.max_functional_unit_amount <= cap.max_functional_unit_amount,
            "study_unqualified_resource_bounds"
        );
        Ok(())
    }
}
