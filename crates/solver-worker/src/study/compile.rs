use super::{
    contracts::{
        Bounds, COMPILER, CalculationRef, CoverageGap, DatasetRef, Exchange, INPUT_SCHEMA,
        Instance, InventoryAxis, MethodAxis, MethodMappingEvidence, NormalizedModel, NumericInput,
        PROFILE, Port, PreparedInput, RESULT_SCHEMA, SourceInput, StudyResult,
        UnmatchedElementaryFlow, View,
    },
    identity::{artifact_bytes, semantic_hash, sha256},
    source,
};
use crate::{
    signed_flow::{SignedFlowDirection, normalize_reference_coefficient, signed_coefficient},
    static_lcia_cache::{BundleCatalogState, StaticLciaDirection, VerifiedStaticLciaBundle},
    tidas_process_semantics::{TidasAllocationResolution, resolve_tidas_process_allocations},
};
use anyhow::{Context, ensure};
use serde_json::json;
use solver_core::{ModelSparseData, NumericOptions, SolveOptions, SolverService, SparseTriplet};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::Arc,
    time::Instant,
};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub(super) struct Factor {
    pub(super) flow: DatasetRef,
    pub(super) direction: String,
    pub(super) value: f64,
}
/// Verified complete canonical elementary flow catalog extracted from a complete
/// `VerifiedStaticLciaBundle`, bound to the bundle's `study.method-source.v1` hash so it can be
/// reused across local batch runs without re-allocating per item.
#[derive(Debug, Clone)]
pub struct VerifiedCanonicalCatalog {
    source_hash: String,
    bundle_proof_digest: [u8; 32],
    flows: Arc<BTreeSet<(DatasetRef, String)>>,
}

impl VerifiedCanonicalCatalog {
    /// Extract the complete canonical elementary flow catalog from a verified static LCIA bundle.
    /// Returns `Ok(None)` when `bundle` only materialized an intentional method subset, and
    /// returns an error when a previously verified complete bundle was modified after verification.
    pub fn from_static(bundle: &VerifiedStaticLciaBundle) -> anyhow::Result<Option<Self>> {
        let bundle_proof_digest = match bundle.catalog_state() {
            BundleCatalogState::Complete(digest) => digest,
            BundleCatalogState::Partial => return Ok(None),
            BundleCatalogState::Tampered => anyhow::bail!("study_static_bundle_tampered"),
        };
        let source_hash = semantic_hash("study.method-source.v1", &bundle.source_evidence)?;
        let mut seen = HashSet::new();
        let mut flows = BTreeSet::new();
        for method in &bundle.methods {
            let Some(method_factors) = bundle.factors_by_method.get(&method.method_id) else {
                return Ok(None);
            };
            for factor in method_factors {
                if seen.insert((
                    factor.flow_id,
                    factor.direction,
                    factor.flow_version.as_str(),
                )) {
                    flows.insert((
                        DatasetRef {
                            id: factor.flow_id.to_string(),
                            version: factor.flow_version.clone(),
                        },
                        match factor.direction {
                            StaticLciaDirection::Input => "Input",
                            StaticLciaDirection::Output => "Output",
                        }
                        .into(),
                    ));
                }
            }
        }
        Ok(Some(Self {
            source_hash,
            bundle_proof_digest,
            flows: Arc::new(flows),
        }))
    }
}

/// Borrows an immutable `VerifiedStaticLciaBundle` together with its pre-verified
/// `VerifiedCanonicalCatalog` for the lifetime of a batch or single preparation.
/// Because Rust's borrow checker prevents mutating `bundle` while this handle is alive, the
/// full-bundle cryptographic proof is verified once at construction and `select_methods`
/// reuses it in `O(selected_methods)` time without re-hashing the full factor catalog per item.
#[derive(Debug, Clone)]
pub struct VerifiedBundleCatalog<'a> {
    bundle: &'a VerifiedStaticLciaBundle,
    catalog: VerifiedCanonicalCatalog,
}

impl<'a> VerifiedBundleCatalog<'a> {
    pub fn from_static(bundle: &'a VerifiedStaticLciaBundle) -> anyhow::Result<Option<Self>> {
        Ok(VerifiedCanonicalCatalog::from_static(bundle)?.map(|catalog| Self { bundle, catalog }))
    }

    pub fn select_methods(&self, refs: &[DatasetRef]) -> anyhow::Result<VerifiedMethods> {
        VerifiedMethods::build_from_static_with_verified_catalog(
            self.bundle,
            refs,
            Some(&self.catalog),
        )
    }
}

/// Constructed from the existing verified pinned bundle; arbitrary request factors are never used.
#[derive(Debug, Clone)]
pub struct VerifiedMethods {
    pub(super) axes: Vec<MethodAxis>,
    pub(super) factors: Vec<Vec<Factor>>,
    pub(super) source_hash: String,
    /// Verified complete canonical elementary flow identities `(DatasetRef, direction)` across
    /// all methods in the static LCIA bundle. `None` when the bundle only loaded a method subset
    /// or was constructed without a complete static catalog (fail-closed: local
    /// `StudyResult.methodMappingEvidence` omits canonical-vs-foreign decomposition).
    pub(super) canonical_catalog_flows: Option<Arc<BTreeSet<(DatasetRef, String)>>>,
}
impl VerifiedMethods {
    /// Recover exact selected factors/known-zero coverage from a verified immutable input.
    /// Scenario amount edits preserve the inventory universe; no live factor lookup is performed.
    pub fn from_frozen(input: &PreparedInput, refs: &[DatasetRef]) -> anyhow::Result<Self> {
        validate_execution(input)?;
        let mut axes = Vec::new();
        let mut factors = Vec::new();
        let mut seen = BTreeSet::new();
        for reference in refs {
            ensure!(seen.insert(reference.id.clone()), "study_duplicate_method");
            let (index, metadata) = input
                .numeric
                .method_axes
                .iter()
                .enumerate()
                .find(|(_, a)| a.id == reference.id && a.version == reference.version)
                .context("study_frozen_method_unavailable")?;
            axes.push(metadata.clone());
            let mut selected = Vec::new();
            for (column, inventory) in input.numeric.inventory_axes.iter().enumerate() {
                if !input
                    .coverage
                    .iter()
                    .any(|gap| gap.method == *reference && gap.inventory_index == column)
                {
                    selected.push(Factor {
                        flow: inventory.flow.clone(),
                        direction: inventory.direction.clone(),
                        value: input.numeric.c[index][column],
                    });
                }
            }
            factors.push(selected);
        }
        ensure!(
            !refs.is_empty() && refs.len() <= input.limits.max_methods,
            "study_method_limit"
        );
        let canonical_catalog_flows = input.canonical_catalog_verified.then(|| {
            Arc::new(
                input
                    .canonical_catalog_columns
                    .iter()
                    .filter_map(|&col| input.numeric.inventory_axes.get(col))
                    .map(|inv| (inv.flow.clone(), inv.direction.clone()))
                    .collect(),
            )
        });
        Ok(Self {
            axes,
            factors,
            source_hash: input.method_source_hash.clone(),
            canonical_catalog_flows,
        })
    }
    pub fn from_static(
        bundle: &VerifiedStaticLciaBundle,
        refs: &[DatasetRef],
    ) -> anyhow::Result<Self> {
        if let Some(verified) = VerifiedBundleCatalog::from_static(bundle)? {
            verified.select_methods(refs)
        } else {
            Self::from_static_without_catalog(bundle, refs)
        }
    }
    /// Construct verified selected methods without building the full canonical elementary flow
    /// catalog (used by hosted compilers and local subcommands that do not emit local
    /// canonical-vs-foreign `methodMappingEvidence`).
    pub fn from_static_without_catalog(
        bundle: &VerifiedStaticLciaBundle,
        refs: &[DatasetRef],
    ) -> anyhow::Result<Self> {
        ensure!(
            !matches!(bundle.catalog_state(), BundleCatalogState::Tampered),
            "study_static_bundle_tampered"
        );
        Self::build_from_static_with_verified_catalog(bundle, refs, None)
    }
    /// Construct verified selected methods sharing a pre-extracted `VerifiedCanonicalCatalog`
    /// verified against the same static LCIA bundle `source_hash` and proof digest.
    pub fn from_static_with_catalog(
        bundle: &VerifiedStaticLciaBundle,
        refs: &[DatasetRef],
        catalog: Option<&VerifiedCanonicalCatalog>,
    ) -> anyhow::Result<Self> {
        let state = bundle.catalog_state();
        ensure!(
            !matches!(state, BundleCatalogState::Tampered),
            "study_static_bundle_tampered"
        );
        if let Some(verified) = catalog {
            let source_hash = semantic_hash("study.method-source.v1", &bundle.source_evidence)?;
            let BundleCatalogState::Complete(bundle_proof_digest) = state else {
                anyhow::bail!("study_canonical_catalog_incomplete_bundle");
            };
            ensure!(
                verified.source_hash == source_hash
                    && verified.bundle_proof_digest == bundle_proof_digest,
                "study_canonical_catalog_source_mismatch"
            );
        }
        Self::build_from_static_with_verified_catalog(bundle, refs, catalog)
    }
    fn build_from_static_with_verified_catalog(
        bundle: &VerifiedStaticLciaBundle,
        refs: &[DatasetRef],
        catalog: Option<&VerifiedCanonicalCatalog>,
    ) -> anyhow::Result<Self> {
        ensure!(
            !refs.is_empty() && refs.len() <= Bounds::default().max_methods,
            "study_method_limit"
        );
        let mut axes = Vec::new();
        let mut factors = Vec::new();
        let mut seen = BTreeSet::new();
        for r in refs {
            ensure!(seen.insert(r.id.clone()), "study_duplicate_method");
            let id = Uuid::parse_str(&r.id)?;
            let metadata = bundle
                .methods
                .iter()
                .find(|m| m.method_id == id && m.method_version == r.version)
                .context("study_exact_method_missing")?;
            axes.push(MethodAxis {
                id: r.id.clone(),
                version: r.version.clone(),
                unit: metadata.unit.clone(),
            });
            factors.push(
                crate::lcia_nonregional::prepare_static_method(bundle, id, &r.version)?
                    .into_iter()
                    .map(|f| Factor {
                        flow: DatasetRef {
                            id: f.flow_id.to_string(),
                            version: f.flow_version,
                        },
                        direction: match f.direction {
                            StaticLciaDirection::Input => "Input",
                            StaticLciaDirection::Output => "Output",
                        }
                        .into(),
                        value: f.value,
                    })
                    .collect(),
            );
        }
        let source_hash = semantic_hash("study.method-source.v1", &bundle.source_evidence)?;
        let canonical_catalog_flows = catalog.map(|verified| Arc::clone(&verified.flows));
        Ok(Self {
            axes,
            factors,
            source_hash,
            canonical_catalog_flows,
        })
    }
}
fn direction(value: &str) -> SignedFlowDirection {
    if value == "Input" {
        SignedFlowDirection::Input
    } else {
        SignedFlowDirection::Output
    }
}
fn instance<'a>(model: &'a NormalizedModel, port: &Port) -> anyhow::Result<&'a Instance> {
    model
        .instances
        .iter()
        .find(|i| i.id == port.instance_id)
        .context("study_port_instance")
}
fn exchange<'a>(model: &'a NormalizedModel, port: &Port) -> anyhow::Result<&'a Exchange> {
    instance(model, port)?
        .exchanges
        .iter()
        .find(|e| e.id == port.exchange_id)
        .context("study_port_exchange")
}
fn key(port: &Port) -> (String, String) {
    (port.instance_id.clone(), port.exchange_id.clone())
}
fn view(model: &NormalizedModel, port: Port) -> anyhow::Result<View> {
    let e = exchange(model, &port)?;
    ensure!(e.kind != "Elementary flow", "study_reference_kind");
    let pivot =
        normalize_reference_coefficient(signed_coefficient(direction(&e.direction), e.amount)?)?;
    Ok(View {
        port,
        flow: e.flow.clone(),
        unit: e.unit.clone(),
        pivot: pivot.coefficient,
    })
}
fn is_legacy_share(declaration: Option<&serde_json::Value>) -> bool {
    let Some(allocation) = declaration.and_then(|d| d.get("allocation")) else {
        return false;
    };
    let entry = match allocation.as_array() {
        Some(entries) if entries.len() == 1 => &entries[0],
        Some(_) => return false,
        None => allocation,
    };
    entry.as_object().is_some_and(|e| {
        e.contains_key("@allocatedFraction") && !e.contains_key("@internalReferenceToCoProduct")
    })
}
fn fractions(instance: &Instance, pivot: &str) -> anyhow::Result<Vec<f64>> {
    let rows = instance
        .exchanges
        .iter()
        .map(|e| {
            let mut v = json!({"@dataSetInternalID":e.id,"exchangeDirection":e.direction});
            if let Some(a) = &e.allocations {
                v["allocations"] = a.clone();
            }
            v
        })
        .collect::<Vec<_>>();
    let borrowed = rows.iter().collect::<Vec<_>>();
    let resolved = resolve_tidas_process_allocations(&borrowed, pivot)?;
    for index in &resolved.allocation_target_indices {
        ensure!(
            instance.exchanges[*index].kind != "Elementary flow",
            "study_allocation_target_kind"
        );
    }
    let nonreference = pivot != instance.reference_exchange_id;
    let has_target = !resolved.allocation_target_indices.is_empty();
    if nonreference {
        let legacy_pivot = instance
            .exchanges
            .iter()
            .find(|e| e.id == pivot)
            .is_some_and(|e| e.direction == "Output" && is_legacy_share(e.allocations.as_ref()));
        ensure!(
            has_target || legacy_pivot,
            "study_missing_product_allocation"
        );
    }
    Ok(resolved
        .exchanges
        .into_iter()
        .enumerate()
        .map(|(index, r)| {
            if instance.exchanges[index].id == pivot {
                return 1.0;
            }
            match r {
                TidasAllocationResolution::Explicit { fraction }
                | TidasAllocationResolution::LegacyInferredReference { fraction } => fraction,
                TidasAllocationResolution::SparseZero => 0.0,
                TidasAllocationResolution::Undeclared
                | TidasAllocationResolution::LegacyEmptyUndeclared => {
                    if nonreference {
                        0.0
                    } else {
                        1.0
                    }
                }
            }
        })
        .collect())
}
fn calc_ref() -> CalculationRef {
    CalculationRef {
        kind: "calculation_contract".into(),
        schema: "lca.calculation-contract.v1".into(),
        sha256: crate::calculation_contract::fingerprint().into(),
    }
}
pub(super) fn identities(input: &PreparedInput) -> anyhow::Result<(String, Option<String>)> {
    let mut payload = json!({"profileId":input.profile_id,"compilerVersion":input.compiler_version,"calculationContractRef":input.calculation_contract_ref,"model":input.model,"numeric":input.numeric,"coverage":input.coverage,"methodSourceHash":input.method_source_hash});
    if !input.unmatched_factor_columns.is_empty() {
        payload["unmatchedFactorColumns"] = json!(input.unmatched_factor_columns);
    }
    if input.canonical_catalog_verified {
        payload["canonicalCatalogVerified"] = json!(true);
    }
    if !input.canonical_catalog_columns.is_empty() {
        payload["canonicalCatalogColumns"] = json!(input.canonical_catalog_columns);
    }
    let model = semantic_hash("study.model.v1", &payload)?;
    let hash=input.study_binding.as_ref().map(|b|semantic_hash("study.input.v1",&json!({"studyBinding":b,"modelHash":model,"profileId":input.profile_id,"compilerVersion":input.compiler_version,"calculationContractRef":input.calculation_contract_ref}))).transpose()?;
    Ok((model, hash))
}
pub(super) fn catalog_attestation(input: &PreparedInput) -> anyhow::Result<String> {
    semantic_hash(
        "study.canonical-catalog-attestation.v1",
        &json!({
            "profileId": input.profile_id,
            "modelHash": input.model_hash,
            "methodSourceHash": input.method_source_hash,
            "canonicalCatalogVerified": input.canonical_catalog_verified,
            "canonicalCatalogColumns": input.canonical_catalog_columns,
        }),
    )
}
pub(super) fn verify_identities(input: &PreparedInput) -> anyhow::Result<()> {
    let (model, hash) = identities(input)?;
    ensure!(
        model == input.model_hash && hash == input.input_hash,
        "study_semantic_hash_mismatch"
    );
    Ok(())
}
/// Compile only immutable source bytes and verified factors. Authorization and acquisition are W06.
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
pub fn prepare(
    bytes: &[u8],
    methods: &VerifiedMethods,
    bounds: &Bounds,
) -> anyhow::Result<PreparedInput> {
    let started = Instant::now();
    bounds.validate()?;
    ensure!(
        bytes.len() <= bounds.max_source_bytes,
        "study_source_bytes_limit"
    );
    ensure!(
        bytes.len().saturating_mul(8) <= bounds.max_owned_bytes,
        "study_owned_memory_limit"
    );
    let source: SourceInput = super::json::from_slice(bytes)?;
    ensure!(
        !methods.axes.is_empty() && methods.axes.len() <= bounds.max_methods,
        "study_method_limit"
    );
    ensure!(
        methods
            .axes
            .iter()
            .map(|m| DatasetRef {
                id: m.id.clone(),
                version: m.version.clone()
            })
            .collect::<Vec<_>>()
            == source.method_refs,
        "study_method_binding"
    );
    ensure!(
        source
            .method_refs
            .iter()
            .map(|r| &r.id)
            .collect::<BTreeSet<_>>()
            .len()
            == source.method_refs.len(),
        "study_duplicate_method"
    );
    let (model, normalized_owned_bytes) =
        source::normalize(&source, bounds, bytes.len().saturating_mul(8))?;
    compile_model(
        bytes,
        &source,
        model,
        normalized_owned_bytes,
        methods,
        bounds,
        None,
        started,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compile_model(
    bytes: &[u8],
    source: &SourceInput,
    model: NormalizedModel,
    normalized_owned_bytes: usize,
    methods: &VerifiedMethods,
    bounds: &Bounds,
    local_amount: Option<f64>,
    started: Instant,
) -> anyhow::Result<PreparedInput> {
    let compiled = compile_numeric(
        &model,
        &source.method_refs,
        source.study_binding.as_ref(),
        bytes.len(),
        normalized_owned_bytes,
        methods,
        bounds,
        local_amount,
    )?;
    let mut input = PreparedInput {
        schema_version: INPUT_SCHEMA.into(),
        profile_id: if local_amount.is_some() {
            super::local::PROFILE.into()
        } else {
            PROFILE.into()
        },
        compiler_version: COMPILER.into(),
        calculation_contract_ref: calc_ref(),
        source_hash: sha256(bytes),
        model_hash: String::new(),
        input_hash: None,
        study_binding: source.study_binding.clone(),
        model,
        numeric: compiled.numeric,
        coverage: compiled.coverage,
        unmatched_factor_columns: compiled.unmatched_factor_columns,
        canonical_catalog_verified: compiled.canonical_catalog_verified,
        canonical_catalog_columns: compiled.canonical_catalog_columns,
        method_source_hash: methods.source_hash.clone(),
        limits: bounds.clone(),
        canonical_catalog_attestation: None,
    };
    let (hash, input_hash) = identities(&input)?;
    input.model_hash = hash;
    input.input_hash = input_hash;
    if local_amount.is_some() {
        input.canonical_catalog_attestation = Some(catalog_attestation(&input)?);
    }
    artifact_bytes(&input)?;
    ensure!(
        started.elapsed().as_millis() <= u128::from(bounds.max_elapsed_millis),
        "study_compile_time_limit"
    );
    Ok(input)
}

pub(super) struct CompiledNumericOutput {
    pub(super) numeric: NumericInput,
    pub(super) coverage: Vec<CoverageGap>,
    pub(super) unmatched_factor_columns: Vec<Vec<usize>>,
    pub(super) canonical_catalog_verified: bool,
    pub(super) canonical_catalog_columns: Vec<usize>,
}

#[allow(
    clippy::too_many_lines,
    clippy::many_single_char_names,
    clippy::too_many_arguments
)]
pub(super) fn compile_numeric(
    model: &NormalizedModel,
    method_refs: &[DatasetRef],
    study_binding: Option<&super::contracts::StudyBinding>,
    source_bytes_len: usize,
    normalized_owned_bytes: usize,
    methods: &VerifiedMethods,
    bounds: &Bounds,
    local_amount: Option<f64>,
) -> anyhow::Result<CompiledNumericOutput> {
    let mut ports = BTreeMap::new();
    for i in &model.instances {
        let p = Port {
            instance_id: i.id.clone(),
            exchange_id: i.reference_exchange_id.clone(),
        };
        ports.insert(key(&p), p);
    }
    for e in &model.connections {
        let supplier = exchange(model, &e.supplier)?;
        let consumer = exchange(model, &e.consumer)?;
        ensure!(
            supplier.flow == consumer.flow
                && supplier.unit_identity == consumer.unit_identity
                && supplier.unit == consumer.unit
                && supplier.kind != "Elementary flow"
                && consumer.kind != "Elementary flow",
            "study_connection_identity_mismatch"
        );
        ensure!(
            e.consumer.exchange_id != instance(model, &e.consumer)?.reference_exchange_id,
            "study_consumed_reference_unsupported"
        );
        let s = signed_coefficient(direction(&supplier.direction), supplier.amount)?;
        let c = signed_coefficient(direction(&consumer.direction), consumer.amount)?;
        ensure!(
            (s != 0.0 && s.is_sign_positive() != c.is_sign_positive()) || c == 0.0,
            "study_connection_direction_mismatch flow={} version={} supplier_instance={} supplier_exchange={} supplier_direction={} supplier_amount={:e} supplier_coefficient={:e} consumer_instance={} consumer_exchange={} consumer_direction={} consumer_amount={:e} consumer_coefficient={:e}",
            supplier.flow.id,
            supplier.flow.version,
            e.supplier.instance_id,
            e.supplier.exchange_id,
            supplier.direction,
            supplier.amount,
            s,
            e.consumer.instance_id,
            e.consumer.exchange_id,
            consumer.direction,
            consumer.amount,
            c
        );
        ports.insert(key(&e.supplier), e.supplier.clone());
    }
    ensure!(ports.len() <= bounds.max_views, "study_view_limit");
    let views = ports
        .into_values()
        .map(|p| view(model, p))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let n = views.len();
    let mut axis = BTreeMap::new();
    let mut axis_units = BTreeMap::new();
    for i in &model.instances {
        for e in &i.exchanges {
            if e.kind == "Elementary flow" {
                let axis_key = (
                    e.flow.id.clone(),
                    e.flow.version.clone(),
                    e.direction.clone(),
                );
                let units = (e.unit.clone(), e.unit_identity.clone());
                if let Some(previous) = axis_units.insert(axis_key, units.clone()) {
                    ensure!(previous == units, "study_inventory_unit_mismatch");
                }
                axis.insert(
                    (
                        e.flow.id.clone(),
                        e.flow.version.clone(),
                        e.direction.clone(),
                    ),
                    InventoryAxis {
                        flow: e.flow.clone(),
                        direction: e.direction.clone(),
                        unit: e.unit.clone(),
                    },
                );
            }
        }
    }
    // Local inputs can explicitly carry a complete empty inventory. Hosted Study admission stays unchanged.
    ensure!(
        !axis.is_empty() || local_amount.is_some(),
        "study_empty_inventory_unsupported"
    );
    let inventory_axes = axis.into_values().collect::<Vec<_>>();
    let m = inventory_axes.len();
    let k = methods.axes.len();
    let cells = n
        .checked_mul(n)
        .and_then(|a| m.checked_mul(n).and_then(|b| a.checked_add(b)))
        .and_then(|a| k.checked_mul(m).and_then(|b| a.checked_add(b)))
        .context("study_dimension_overflow")?;
    ensure!(cells <= bounds.max_dense_cells, "study_matrix_memory_limit");
    ensure!(
        source_bytes_len
            .saturating_mul(8)
            .saturating_add(normalized_owned_bytes)
            .saturating_add(cells.saturating_mul(64))
            <= bounds.max_owned_bytes,
        "study_owned_memory_limit"
    );
    let mut a = vec![vec![0.0; n]; n];
    let mut b = vec![vec![0.0; n]; m];
    let mut c = vec![vec![0.0; m]; k];
    let mut y = vec![0.0; n];
    for (column, v) in views.iter().enumerate() {
        let i = instance(model, &v.port)?;
        let pivot = exchange(model, &v.port)?;
        let shares = fractions(i, &v.port.exchange_id)?;
        for (e, share) in i.exchanges.iter().zip(shares) {
            if e.id == v.port.exchange_id {
                continue;
            }
            let value = normalized_amount(e.amount, share, pivot.amount.abs())?;
            ensure!(value.is_finite(), "study_nonfinite_coefficient");
            if e.kind == "Elementary flow" {
                let row = inventory_axes
                    .iter()
                    .position(|axis| axis.flow == e.flow && axis.direction == e.direction)
                    .unwrap();
                b[row][column] += value;
                continue;
            }
            let p = Port {
                instance_id: i.id.clone(),
                exchange_id: e.id.clone(),
            };
            if let Some(connection) = model.connections.iter().find(|c| c.consumer == p) {
                ensure!(
                    !model.cutoffs.iter().any(|c| c.port == p),
                    "study_connected_cutoff_conflict"
                );
                let row = views
                    .iter()
                    .position(|v| v.port == connection.supplier)
                    .unwrap();
                a[row][column] +=
                    -signed_coefficient(direction(&e.direction), value)? / views[row].pivot;
            } else if value != 0.0 {
                ensure!(
                    model.cutoffs.iter().any(|c| c.port == p)
                        || model.connections.iter().any(|c| c.supplier == p),
                    "study_undeclared_boundary:{}:{}",
                    i.id,
                    e.id
                );
            }
        }
    }
    let reference = view(model, model.reference.clone())?;
    let reference_index = views
        .iter()
        .position(|v| v.port == model.reference)
        .unwrap();
    y[reference_index] = local_amount.unwrap_or(1.0);
    ensure!(
        y[reference_index].is_finite()
            && y[reference_index] > 0.0
            && y[reference_index] <= bounds.max_functional_unit_amount,
        "local_functional_amount"
    );
    if let Some(binding) = study_binding {
        ensure!(
            !binding.study_revision_id.is_empty()
                && binding.study_revision_content_hash.len() == 64,
            "study_revision_binding"
        );
        let fu = &binding.definition.functional_unit;
        let amount = fu.amount.parse::<f64>()?;
        ensure!(
            amount.is_finite()
                && amount > 0.0
                && amount <= bounds.max_functional_unit_amount
                && fu.reference_flow_id == reference.flow.id
                && fu.unit == reference.unit,
            "study_functional_unit_mismatch"
        );
        ensure!(
            binding
                .definition
                .method_refs
                .iter()
                .map(|r| DatasetRef {
                    id: r.id.clone(),
                    version: r.version.clone()
                })
                .collect::<Vec<_>>()
                == method_refs
                && binding
                    .definition
                    .method_refs
                    .iter()
                    .all(|r| r.r#type == "datasetRevision" && r.dataset_type == "lciamethod"),
            "study_definition_method_binding"
        );
        y[reference_index] = amount;
    }
    let mut coverage = Vec::new();
    let mut unmatched_factor_columns = if local_amount.is_some() {
        vec![Vec::new(); methods.factors.len()]
    } else {
        Vec::new()
    };
    for (row, factors) in methods.factors.iter().enumerate() {
        for (column, axis) in inventory_axes.iter().enumerate() {
            let matches = factors
                .iter()
                .filter(|f| f.flow == axis.flow && f.direction == axis.direction)
                .collect::<Vec<_>>();
            ensure!(matches.len() <= 1, "study_factor_selection_not_unique");
            if let Some(f) = matches.first() {
                ensure!(f.value.is_finite(), "study_nonfinite_factor");
                c[row][column] = f.value;
            } else if local_amount.is_none() {
                // Historical Study replay preserves its coverage representation. Local Model
                // calculation treats the verified method as sparse: undefined factors add no impact.
                coverage.push(CoverageGap {
                    method: method_refs[row].clone(),
                    inventory_index: column,
                });
            } else {
                unmatched_factor_columns[row].push(column);
            }
        }
    }
    if unmatched_factor_columns.iter().all(Vec::is_empty) {
        unmatched_factor_columns.clear();
    }
    let (canonical_catalog_verified, canonical_catalog_columns) = if let (Some(_), Some(catalog)) =
        (local_amount, methods.canonical_catalog_flows.as_ref())
    {
        let columns = inventory_axes
            .iter()
            .enumerate()
            .filter_map(|(column, axis)| {
                catalog
                    .contains(&(axis.flow.clone(), axis.direction.clone()))
                    .then_some(column)
            })
            .collect();
        (true, columns)
    } else {
        (false, Vec::new())
    };
    for value in a.iter_mut().chain(&mut b).chain(&mut c).flatten() {
        ensure!(value.is_finite(), "study_aggregate_overflow");
        if *value == 0.0 {
            *value = 0.0;
        }
    }
    let nnz = a
        .iter()
        .chain(&b)
        .chain(&c)
        .flatten()
        .filter(|v| **v != 0.0)
        .count();
    ensure!(nnz <= bounds.max_nonzeros, "study_nnz_limit");
    Ok(CompiledNumericOutput {
        numeric: NumericInput {
            views,
            inventory_axes,
            method_axes: methods.axes.clone(),
            reference,
            a,
            b,
            c,
            y,
        },
        coverage,
        unmatched_factor_columns,
        canonical_catalog_verified,
        canonical_catalog_columns,
    })
}
/// Evaluate amount*share/pivot without overflowing or erasing a finite intermediate.
/// Final values below the smallest subnormal or above finite f64 are rejected.
pub(super) fn normalized_amount(amount: f64, share: f64, pivot: f64) -> anyhow::Result<f64> {
    ensure!(
        amount.is_finite() && share.is_finite() && share >= 0.0 && pivot.is_finite() && pivot > 0.0,
        "study_invalid_normalization"
    );
    if amount == 0.0 || share == 0.0 {
        return Ok(0.0);
    }
    let (a, ae) = binary_parts(amount.abs());
    let (b, be) = binary_parts(share);
    let (p, pe) = binary_parts(pivot);
    let mut mantissa = (a * b) / p;
    let mut exponent = ae + be - pe;
    if mantissa >= 2.0 {
        mantissa *= 0.5;
        exponent += 1;
    } else if mantissa < 1.0 {
        mantissa *= 2.0;
        exponent -= 1;
    }
    ensure!(exponent >= -1074, "study_normalization_underflow");
    ensure!(exponent <= 1023, "study_normalization_overflow");
    let power = if exponent >= -1022 {
        f64::from_bits(u64::try_from(exponent + 1023)? << 52)
    } else {
        f64::from_bits(1u64 << u32::try_from(exponent + 1074)?)
    };
    let value = mantissa * power;
    ensure!(value.is_finite(), "study_normalization_overflow");
    ensure!(value != 0.0, "study_normalization_underflow");
    Ok(value.copysign(amount))
}
fn binary_parts(value: f64) -> (f64, i32) {
    let bits = value.to_bits();
    let fraction = bits & ((1u64 << 52) - 1);
    let encoded = i32::try_from((bits >> 52) & 0x7ff).expect("eleven-bit exponent");
    if encoded != 0 {
        (f64::from_bits((1023u64 << 52) | fraction), encoded - 1023)
    } else {
        let highest = fraction.ilog2();
        let normalized = fraction << (52 - highest);
        (
            f64::from_bits((1023u64 << 52) | (normalized & ((1u64 << 52) - 1))),
            i32::try_from(highest).expect("mantissa exponent") - 1074,
        )
    }
}
fn triplets(matrix: &[Vec<f64>]) -> anyhow::Result<Vec<SparseTriplet>> {
    let mut result = Vec::new();
    for (row, values) in matrix.iter().enumerate() {
        for (col, value) in values.iter().enumerate() {
            ensure!(value.is_finite(), "study_nonfinite_matrix");
            if *value != 0.0 {
                result.push(SparseTriplet {
                    row: i32::try_from(row)?,
                    col: i32::try_from(col)?,
                    value: *value,
                });
            }
        }
    }
    Ok(result)
}
/// Local synchronous executor. W06 must isolate this call in a killable resource-limited process.
pub fn execute(input: &PreparedInput) -> anyhow::Result<StudyResult> {
    let started = Instant::now();
    validate_execution(input)?;
    execute_validated(input, started)
}

pub(super) struct SolvedNumeric {
    pub(super) x: Vec<f64>,
    pub(super) g: Vec<f64>,
    pub(super) h: Vec<f64>,
    pub(super) max_residual: f64,
}

pub(super) fn solve_numeric(
    numeric: &NumericInput,
    bounds: &Bounds,
) -> anyhow::Result<SolvedNumeric> {
    let size = numeric.views.len();
    let rows = numeric.inventory_axes.len();
    let methods = numeric.method_axes.len();
    let data = ModelSparseData {
        model_version: Uuid::new_v4(),
        process_count: i32::try_from(size)?,
        // The sparse backend needs positive dimensions. An empty local inventory uses
        // an internal all-zero row only; no synthetic Flow enters the public axes/result.
        flow_count: i32::try_from(rows.max(1))?,
        impact_count: i32::try_from(methods)?,
        technosphere_entries: triplets(&numeric.a)?,
        biosphere_entries: triplets(&numeric.b)?,
        characterization_factors: triplets(&numeric.c)?,
    };
    let service = SolverService::with_exact_zero_policy(bounds.max_owned_bytes, 8.0);
    service.prepare(&data, NumericOptions::default())?;
    let result = service.solve_one(
        data.model_version,
        NumericOptions::default(),
        &numeric.y,
        SolveOptions::default(),
    )?;
    let x = result.x.context("study_missing_x")?;
    let mut g = result.g.context("study_missing_g")?;
    if rows == 0 {
        ensure!(g.iter().all(|v| *v == 0.0), "local_empty_inventory_nonzero");
        g.clear();
    }
    let h = result.h.context("study_missing_h")?;
    ensure!(
        x.iter().chain(&g).chain(&h).all(|v| v.is_finite()),
        "study_nonfinite_result"
    );
    let scale = x
        .iter()
        .chain(&numeric.y)
        .fold(1.0_f64, |a, b| a.max(b.abs()));
    ensure!(x.iter().all(|v| *v >= 0.0), "study_negative_activity");
    let mut max_residual = 0.0_f64;
    for (row, demand) in numeric.y.iter().enumerate() {
        let residual = x[row]
            - numeric.a[row]
                .iter()
                .zip(&x)
                .map(|(a, x)| a * x)
                .sum::<f64>()
            - demand;
        max_residual = max_residual.max(residual.abs());
    }
    ensure!(max_residual <= 1e-12 * scale, "study_balance_residual");
    Ok(SolvedNumeric {
        x,
        g,
        h,
        max_residual,
    })
}

fn build_method_mapping_evidence(input: &PreparedInput, g: &[f64]) -> Vec<MethodMappingEvidence> {
    let n = &input.numeric;
    n.method_axes
        .iter()
        .enumerate()
        .map(|(row, axis)| {
            let unmatched_cols = input
                .unmatched_factor_columns
                .get(row)
                .map_or(&[][..], Vec::as_slice);
            let mut characterized_flow_count = 0usize;
            let mut explicit_zero_flow_count = 0usize;
            let mut unmatched_flow_count = 0usize;
            let mut unmatched_flows = Vec::new();
            let mut not_applicable_canonical_flow_count = 0usize;
            let mut unmapped_foreign_flow_count = 0usize;
            let mut unmapped_foreign_flows = Vec::new();
            for (col, inv) in n.inventory_axes.iter().enumerate() {
                let amount = g[col];
                if amount == 0.0 {
                    continue;
                }
                if unmatched_cols.binary_search(&col).is_ok() {
                    let entry = UnmatchedElementaryFlow {
                        flow_id: inv.flow.id.clone(),
                        flow_version: inv.flow.version.clone(),
                        direction: inv.direction.clone(),
                        amount,
                    };
                    unmatched_flow_count += 1;
                    if input.canonical_catalog_verified {
                        if input.canonical_catalog_columns.binary_search(&col).is_ok() {
                            not_applicable_canonical_flow_count += 1;
                        } else {
                            unmapped_foreign_flow_count += 1;
                            unmapped_foreign_flows.push(entry.clone());
                        }
                    }
                    unmatched_flows.push(entry);
                } else if n.c[row][col] == 0.0 {
                    explicit_zero_flow_count += 1;
                } else {
                    characterized_flow_count += 1;
                }
            }
            let sort_unmatched = |list: &mut Vec<UnmatchedElementaryFlow>| {
                list.sort_by(|a, b| {
                    a.flow_id
                        .cmp(&b.flow_id)
                        .then_with(|| a.flow_version.cmp(&b.flow_version))
                        .then_with(|| a.direction.cmp(&b.direction))
                });
            };
            sort_unmatched(&mut unmatched_flows);
            let (
                not_applicable_canonical_flow_count,
                unmapped_foreign_flow_count,
                unmapped_foreign_flows,
            ) = if input.canonical_catalog_verified {
                sort_unmatched(&mut unmapped_foreign_flows);
                (
                    Some(not_applicable_canonical_flow_count),
                    Some(unmapped_foreign_flow_count),
                    Some(unmapped_foreign_flows),
                )
            } else {
                (None, None, None)
            };
            MethodMappingEvidence {
                method_id: axis.id.clone(),
                method_version: axis.version.clone(),
                characterized_flow_count,
                explicit_zero_flow_count,
                unmatched_flow_count,
                unmatched_flows,
                not_applicable_canonical_flow_count,
                unmapped_foreign_flow_count,
                unmapped_foreign_flows,
            }
        })
        .collect()
}

pub(super) fn execute_validated(
    input: &PreparedInput,
    started: Instant,
) -> anyhow::Result<StudyResult> {
    let solved = solve_numeric(&input.numeric, &input.limits)?;
    let elapsed_millis = u64::try_from(started.elapsed().as_millis())?;
    ensure!(
        elapsed_millis <= input.limits.max_elapsed_millis,
        "study_execution_time_limit"
    );
    let method_mapping_evidence = if input.profile_id == super::local::PROFILE {
        build_method_mapping_evidence(input, &solved.g)
    } else {
        Vec::new()
    };
    Ok(StudyResult {
        schema_version: RESULT_SCHEMA.into(),
        profile_id: input.profile_id.clone(),
        compiler_version: COMPILER.into(),
        calculation_contract_ref: calc_ref(),
        model_hash: input.model_hash.clone(),
        input_hash: input.input_hash.clone(),
        prepared_artifact_sha256: sha256(&artifact_bytes(input)?),
        x: solved.x,
        g: solved.g,
        h: solved.h,
        coverage: input.coverage.clone(),
        quality_findings: input.model.quality_findings.clone(),
        max_residual: solved.max_residual,
        elapsed_millis,
        business_pilot_qualified: false,
        complete_lcia_scores: input.coverage.is_empty(),
        method_mapping_evidence,
    })
}

pub(super) fn validate_execution(input: &PreparedInput) -> anyhow::Result<()> {
    input.limits.validate()?;
    validate_execution_profile(input, PROFILE)
}

pub(super) fn validate_execution_profile(
    input: &PreparedInput,
    profile: &str,
) -> anyhow::Result<()> {
    artifact_bytes(input)?;
    verify_identities(input)?;
    ensure!(
        input.schema_version == INPUT_SCHEMA
            && input.profile_id == profile
            && input.compiler_version == COMPILER
            && input.calculation_contract_ref == calc_ref(),
        "study_execution_contract"
    );
    let n = &input.numeric;
    let size = n.views.len();
    let rows = n.inventory_axes.len();
    let methods = n.method_axes.len();
    ensure!(
        size > 0
            && size <= input.limits.max_views
            && (rows > 0 || profile == super::local::PROFILE)
            && methods > 0
            && methods <= input.limits.max_methods,
        "study_execution_dimensions"
    );
    ensure!(
        profile == super::local::PROFILE
            || (input.unmatched_factor_columns.is_empty()
                && !input.canonical_catalog_verified
                && input.canonical_catalog_columns.is_empty()),
        "study_execution_contract"
    );
    ensure!(
        input.canonical_catalog_verified || input.canonical_catalog_columns.is_empty(),
        "study_execution_contract"
    );
    ensure!(
        n.a.len() == size
            && n.a.iter().all(|r| r.len() == size)
            && n.b.len() == rows
            && n.b.iter().all(|r| r.len() == size)
            && n.c.len() == methods
            && n.c.iter().all(|r| r.len() == rows)
            && n.y.len() == size,
        "study_matrix_dimensions"
    );
    if !input.unmatched_factor_columns.is_empty() {
        ensure!(
            input.unmatched_factor_columns.len() == methods,
            "study_matrix_dimensions"
        );
        for (row, cols) in input.unmatched_factor_columns.iter().enumerate() {
            ensure!(
                cols.windows(2).all(|w| w[0] < w[1])
                    && cols.iter().all(|&col| col < rows && n.c[row][col] == 0.0),
                "study_matrix_dimensions"
            );
        }
    }
    validate_local_catalog_columns(input, rows, methods)?;
    let cells = size
        .checked_mul(size)
        .and_then(|v| rows.checked_mul(size).and_then(|b| v.checked_add(b)))
        .and_then(|v| methods.checked_mul(rows).and_then(|c| v.checked_add(c)))
        .context("study_dimension_overflow")?;
    ensure!(
        cells <= input.limits.max_dense_cells
            && cells.saturating_mul(64) <= input.limits.max_owned_bytes,
        "study_execution_memory_limit"
    );
    ensure!(
        n.a.iter()
            .chain(&n.b)
            .chain(&n.c)
            .flatten()
            .filter(|v| **v != 0.0)
            .count()
            <= input.limits.max_nonzeros,
        "study_nnz_limit"
    );
    ensure!(
        n.y.iter()
            .all(|v| v.is_finite() && *v >= 0.0 && *v <= input.limits.max_functional_unit_amount),
        "study_invalid_demand"
    );
    Ok(())
}

fn validate_local_catalog_columns(
    input: &PreparedInput,
    rows: usize,
    methods: usize,
) -> anyhow::Result<()> {
    let mut seen_inventory = BTreeSet::new();
    for axis in &input.numeric.inventory_axes {
        ensure!(
            seen_inventory.insert((
                axis.flow.id.as_str(),
                axis.flow.version.as_str(),
                axis.direction.as_str(),
            )),
            "study_duplicate_inventory_axis"
        );
    }
    if !input.canonical_catalog_columns.is_empty() {
        ensure!(
            input
                .canonical_catalog_columns
                .windows(2)
                .all(|w| w[0] < w[1])
                && input
                    .canonical_catalog_columns
                    .iter()
                    .all(|&col| col < rows),
            "study_matrix_dimensions"
        );
    }
    if input.canonical_catalog_verified {
        for row in 0..methods {
            let unmatched_cols = input
                .unmatched_factor_columns
                .get(row)
                .map_or(&[][..], Vec::as_slice);
            for col in 0..rows {
                if unmatched_cols.binary_search(&col).is_err() {
                    ensure!(
                        input.canonical_catalog_columns.binary_search(&col).is_ok(),
                        "study_execution_contract"
                    );
                }
            }
        }
    }
    Ok(())
}

pub(super) fn validate_canonical_catalog_provenance(
    input: &PreparedInput,
    trusted_methods: Option<&VerifiedMethods>,
) -> anyhow::Result<()> {
    let Some(methods) = trusted_methods else {
        let expected = catalog_attestation(input)?;
        ensure!(
            input.canonical_catalog_attestation.as_deref() == Some(expected.as_str()),
            "study_canonical_catalog_unattested"
        );
        return Ok(());
    };
    ensure!(
        input.method_source_hash == methods.source_hash,
        "study_canonical_catalog_source_mismatch"
    );
    ensure!(
        input.numeric.method_axes == methods.axes
            && methods.factors.len() == input.numeric.method_axes.len(),
        "study_replay_methods_mismatch"
    );
    let rows = input.numeric.inventory_axes.len();
    let mut expected_unmatched = vec![Vec::new(); methods.factors.len()];
    for (row, factors) in methods.factors.iter().enumerate() {
        for (col, axis) in input.numeric.inventory_axes.iter().enumerate() {
            let matches: Vec<&Factor> = factors
                .iter()
                .filter(|f| f.flow == axis.flow && f.direction == axis.direction)
                .collect();
            ensure!(matches.len() <= 1, "study_factor_selection_not_unique");
            let expected_value = if let Some(factor) = matches.first() {
                ensure!(factor.value.is_finite(), "study_nonfinite_factor");
                if factor.value == 0.0 {
                    0.0
                } else {
                    factor.value
                }
            } else {
                expected_unmatched[row].push(col);
                0.0
            };
            ensure!(
                col < rows && input.numeric.c[row][col].to_bits() == expected_value.to_bits(),
                "study_replay_factors_mismatch"
            );
        }
    }
    if expected_unmatched.iter().all(Vec::is_empty) {
        expected_unmatched.clear();
    }
    ensure!(
        expected_unmatched == input.unmatched_factor_columns,
        "study_replay_unmatched_mismatch"
    );
    if let Some(catalog) = methods.canonical_catalog_flows.as_ref() {
        ensure!(
            input.canonical_catalog_verified,
            "study_canonical_catalog_downgraded"
        );
        let expected: Vec<usize> = input
            .numeric
            .inventory_axes
            .iter()
            .enumerate()
            .filter_map(|(col, axis)| {
                catalog
                    .contains(&(axis.flow.clone(), axis.direction.clone()))
                    .then_some(col)
            })
            .collect();
        ensure!(
            expected == input.canonical_catalog_columns,
            "study_canonical_catalog_mismatch"
        );
    } else {
        ensure!(
            !input.canonical_catalog_verified && input.canonical_catalog_columns.is_empty(),
            "study_canonical_catalog_unverified"
        );
    }
    Ok(())
}
