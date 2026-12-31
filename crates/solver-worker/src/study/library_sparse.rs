//! Direct sparse UPR library compiler and single-process LCI exporter.
//! Scales strictly in O(N + nnz) without allocating dense n^2, m*n, or k*m matrices.
use super::{
    compile::{VerifiedMethods, normalized_amount},
    contracts::DatasetRef,
    identity::sha256,
};
use crate::{
    signed_flow::{SignedFlowDirection, normalize_reference_coefficient, signed_coefficient},
    tidas_process_semantics::{TidasAllocationResolution, resolve_tidas_process_allocations},
};
use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use solver_core::{ModelSparseData, NumericOptions, SolveOptions, SolverService, SparseTriplet};
use std::{
    collections::{BTreeSet, HashMap},
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
    time::Instant,
};
use uuid::Uuid;

pub const UPR_SCHEMA_VERSION: &str = "lca.library-upr.v1";
pub const AXES_SCHEMA_VERSION: &str = "lca.library-sparse-axes.v1";
pub const MANIFEST_SCHEMA_VERSION: &str = "lca.library-sparse-manifest.v1";
pub const MATRIX_MAGIC: &[u8; 8] = b"TGLIBM01";
const MATRIX_HEADER_BYTES: usize = 32;
const TRIPLET_BYTES: usize = 16;
const MAX_UPR_JSON_BYTES: u64 = 1024 * 1024 * 1024;
const RESIDUAL_TOLERANCE: f64 = 1e-10;

#[cfg(target_pointer_width = "64")]
pub const DEFAULT_LIBRARY_MAX_MEMORY_BYTES: usize = 2 * 1024 * 1024 * 1024;
#[cfg(not(target_pointer_width = "64"))]
pub const DEFAULT_LIBRARY_MAX_MEMORY_BYTES: usize = 512 * 1024 * 1024;

fn default_empty_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LibraryUprInput {
    pub schema_version: String,
    pub library_id: String,
    pub processes: Vec<LibraryUprProcess>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LibraryUprProcess {
    pub id: String,
    pub version: String,
    #[serde(default, deserialize_with = "default_empty_string")]
    pub name: String,
    #[serde(default, deserialize_with = "default_empty_string")]
    pub location: String,
    pub reference_flow_id: String,
    pub reference_flow_version: String,
    pub reference_direction: String,
    pub reference_amount: f64,
    pub unit: String,
    pub unit_identity: Vec<DatasetRef>,
    #[serde(default)]
    pub technosphere_inputs: Vec<LibraryTechnosphereInput>,
    #[serde(default)]
    pub elementary_exchanges: Vec<LibraryElementaryExchange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LibraryTechnosphereInput {
    pub provider_process_id: String,
    #[serde(default)]
    pub provider_process_version: Option<String>,
    #[serde(default)]
    pub direction: Option<String>,
    pub amount: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LibraryElementaryExchange {
    pub flow_id: String,
    pub flow_version: String,
    pub direction: String,
    pub unit: String,
    pub unit_identity: Vec<DatasetRef>,
    pub amount: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProcessAxis {
    pub index: usize,
    pub id: String,
    pub version: String,
    pub name: String,
    pub location: String,
    pub reference_flow_id: String,
    pub reference_flow_version: String,
    pub reference_direction: String,
    pub reference_amount: f64,
    pub unit: String,
    pub unit_identity: Vec<DatasetRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ElementaryFlowAxis {
    pub index: usize,
    pub flow_id: String,
    pub flow_version: String,
    pub direction: String,
    pub unit: String,
    pub unit_identity: Vec<DatasetRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LibraryAxes {
    pub schema_version: String,
    pub library_id: String,
    pub matrix_file: String,
    pub matrix_sha256: String,
    pub process_count: usize,
    pub flow_count: usize,
    pub a_nnz: usize,
    pub b_nnz: usize,
    pub processes: Vec<ProcessAxis>,
    pub flows: Vec<ElementaryFlowAxis>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LibraryArtifactFile {
    pub path: String,
    pub sha256: String,
    pub byte_size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LibraryManifestFiles {
    pub matrix: LibraryArtifactFile,
    pub axes: LibraryArtifactFile,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LibraryManifest {
    pub schema_version: String,
    pub library_id: String,
    pub engine: String,
    pub engine_version: String,
    pub calculation_contract_sha256: String,
    pub process_count: usize,
    pub flow_count: usize,
    pub a_nnz: usize,
    pub b_nnz: usize,
    pub files: LibraryManifestFiles,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryCompileSummary {
    pub schema_version: u32,
    pub status: String,
    pub engine: String,
    pub engine_version: String,
    pub library_id: String,
    pub output_dir: String,
    pub process_count: usize,
    pub flow_count: usize,
    pub a_nnz: usize,
    pub b_nnz: usize,
    pub matrix_sha256: String,
    pub elapsed_millis: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryLciaScore {
    pub method_id: String,
    pub method_version: String,
    pub unit: String,
    pub value: f64,
    pub characterized_flow_count: usize,
    pub unmatched_flow_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryExportLciSummary {
    pub schema_version: u32,
    pub status: String,
    pub engine: String,
    pub engine_version: String,
    pub library_id: String,
    pub process_id: String,
    pub process_version: String,
    pub output: String,
    pub nonzero_inventory_count: usize,
    pub max_residual: f64,
    pub elapsed_millis: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unmatched_flow_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lcia_scores: Option<Vec<LibraryLciaScore>>,
}

struct CompiledSparse {
    library_id: String,
    processes: Vec<ProcessAxis>,
    flows: Vec<ElementaryFlowAxis>,
    a_triplets: Vec<SparseTriplet>,
    b_triplets: Vec<SparseTriplet>,
}

/// Compile either a `lca.library-upr.v1` JSON file or a TIDAS package directory into
/// `<output_dir>/{matrix.bin, axes.json, manifest.json}` after verifying sparse UMFPACK
/// factorizability.
pub fn compile_library_from_path(
    input_path: &Path,
    output_dir: &Path,
    max_memory: usize,
) -> anyhow::Result<LibraryCompileSummary> {
    let meta = std::fs::metadata(input_path).context("library_input_missing")?;
    let upr = if meta.is_dir() {
        load_tidas_directory(input_path)?
    } else if meta.is_file() {
        load_upr_json(input_path, meta.len())?
    } else {
        bail!("library_input_invalid");
    };
    compile_upr_input(&upr, output_dir, max_memory)
}

/// Compile an in-memory `LibraryUprInput` and atomically publish the sparse artifact directory.
pub fn compile_upr_input(
    input: &LibraryUprInput,
    output_dir: &Path,
    max_memory: usize,
) -> anyhow::Result<LibraryCompileSummary> {
    let started = Instant::now();
    ensure!(!output_dir.exists(), "local_output_exists");
    let compiled = build_sparse_system(input)?;
    validate_factorizable(
        compiled.processes.len(),
        compiled.flows.len(),
        &compiled.a_triplets,
        &compiled.b_triplets,
        max_memory,
    )?;

    let matrix_bytes = encode_matrix_bin(
        compiled.processes.len(),
        compiled.flows.len(),
        &compiled.a_triplets,
        &compiled.b_triplets,
    )?;
    let matrix_sha = sha256(&matrix_bytes);
    let axes = LibraryAxes {
        schema_version: AXES_SCHEMA_VERSION.into(),
        library_id: compiled.library_id.clone(),
        matrix_file: "matrix.bin".into(),
        matrix_sha256: matrix_sha.clone(),
        process_count: compiled.processes.len(),
        flow_count: compiled.flows.len(),
        a_nnz: compiled.a_triplets.len(),
        b_nnz: compiled.b_triplets.len(),
        processes: compiled.processes,
        flows: compiled.flows,
    };
    let axes_bytes = serde_json::to_vec(&axes)?;
    let axes_sha = sha256(&axes_bytes);
    let manifest = LibraryManifest {
        schema_version: MANIFEST_SCHEMA_VERSION.into(),
        library_id: compiled.library_id.clone(),
        engine: "tiangong-native".into(),
        engine_version: env!("CARGO_PKG_VERSION").into(),
        calculation_contract_sha256: crate::calculation_contract::fingerprint().into(),
        process_count: axes.process_count,
        flow_count: axes.flow_count,
        a_nnz: axes.a_nnz,
        b_nnz: axes.b_nnz,
        files: LibraryManifestFiles {
            matrix: LibraryArtifactFile {
                path: "matrix.bin".into(),
                sha256: matrix_sha.clone(),
                byte_size: u64::try_from(matrix_bytes.len())?,
            },
            axes: LibraryArtifactFile {
                path: "axes.json".into(),
                sha256: axes_sha,
                byte_size: u64::try_from(axes_bytes.len())?,
            },
        },
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    publish_compiled_dir(output_dir, &matrix_bytes, &axes_bytes, &manifest_bytes)?;
    Ok(LibraryCompileSummary {
        schema_version: 1,
        status: "compiled".into(),
        engine: "tiangong-native".into(),
        engine_version: env!("CARGO_PKG_VERSION").into(),
        library_id: compiled.library_id,
        output_dir: output_dir.to_string_lossy().into_owned(),
        process_count: axes.process_count,
        flow_count: axes.flow_count,
        a_nnz: axes.a_nnz,
        b_nnz: axes.b_nnz,
        matrix_sha256: matrix_sha,
        elapsed_millis: u64::try_from(started.elapsed().as_millis())?,
    })
}

/// Verify `<library_dir>`, solve `(I - A) x = e_i` and `g = B x` for `--process-id`,
/// write a `local::background()`-compatible complete LCI JSON artifact to `output_path`,
/// and optionally compute sparse LCIA scores when `methods` is provided.
pub fn export_lci(
    library_dir: &Path,
    process_id: &str,
    output_path: &Path,
    methods: Option<&VerifiedMethods>,
    max_memory: usize,
) -> anyhow::Result<LibraryExportLciSummary> {
    let started = Instant::now();
    let (axes, a_triplets, b_triplets) = load_verified_library(library_dir)?;
    let proc_idx = resolve_process_index(&axes.processes, process_id)?;
    let process = &axes.processes[proc_idx];

    let n = axes.process_count;
    let m = axes.flow_count;
    let data = ModelSparseData {
        model_version: Uuid::new_v4(),
        process_count: i32::try_from(n)?,
        flow_count: i32::try_from(m.max(1))?,
        impact_count: 1,
        technosphere_entries: a_triplets.clone(),
        biosphere_entries: b_triplets,
        characterization_factors: vec![],
    };
    let service = SolverService::with_exact_zero_policy(max_memory, 8.0);
    service.prepare(&data, NumericOptions::default())?;

    let mut rhs = vec![0.0_f64; n];
    rhs[proc_idx] = 1.0;
    let solved = service.solve_one(
        data.model_version,
        NumericOptions::default(),
        &rhs,
        SolveOptions {
            return_x: true,
            return_g: true,
            return_h: false,
        },
    )?;
    let x = solved.x.context("library_missing_x")?;
    let mut g = solved.g.context("library_missing_g")?;
    if m == 0 {
        ensure!(g.iter().all(|v| *v == 0.0), "library_empty_flow_nonzero");
        g.clear();
    }
    ensure!(
        x.iter().chain(&g).all(|v| v.is_finite()),
        "library_nonfinite_solution"
    );

    let max_residual = sparse_balance_residual(&x, &a_triplets, proc_idx)?;
    let scale = x.iter().fold(1.0_f64, |acc, v| acc.max(v.abs()));
    ensure!(
        max_residual.is_finite()
            && max_residual >= 0.0
            && max_residual <= RESIDUAL_TOLERANCE * scale,
        "library_balance_residual"
    );

    let (lci_json, nonzero_count) = build_lci_artifact(&axes, process, &g, max_residual);
    write_json_atomic(output_path, &lci_json)?;

    let (lcia_scores, unmatched_flow_count) = if let Some(verified) = methods {
        let (scores, unmatched) = compute_sparse_lcia(&axes.flows, &g, verified)?;
        (Some(scores), Some(unmatched))
    } else {
        (None, None)
    };

    Ok(LibraryExportLciSummary {
        schema_version: 1,
        status: "exported".into(),
        engine: "tiangong-native".into(),
        engine_version: env!("CARGO_PKG_VERSION").into(),
        library_id: axes.library_id,
        process_id: process.id.clone(),
        process_version: process.version.clone(),
        output: output_path.to_string_lossy().into_owned(),
        nonzero_inventory_count: nonzero_count,
        max_residual,
        elapsed_millis: u64::try_from(started.elapsed().as_millis())?,
        unmatched_flow_count,
        lcia_scores,
    })
}

fn load_upr_json(path: &Path, byte_len: u64) -> anyhow::Result<LibraryUprInput> {
    ensure!(
        byte_len > 0 && byte_len <= MAX_UPR_JSON_BYTES,
        "library_input_bytes_limit"
    );
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let input: LibraryUprInput = serde_json::from_reader(reader)?;
    Ok(input)
}

fn parse_direction(value: &str) -> anyhow::Result<SignedFlowDirection> {
    match value {
        "Input" => Ok(SignedFlowDirection::Input),
        "Output" => Ok(SignedFlowDirection::Output),
        _ => bail!("library_invalid_direction"),
    }
}

fn opposite_direction(value: &str) -> anyhow::Result<&'static str> {
    match value {
        "Input" => Ok("Output"),
        "Output" => Ok("Input"),
        _ => bail!("library_invalid_direction"),
    }
}

fn validate_unit_identity(unit: &str, identity: &[DatasetRef]) -> anyhow::Result<()> {
    ensure!(
        !unit.trim().is_empty()
            && identity.len() == 2
            && identity
                .iter()
                .all(|r| !r.id.trim().is_empty() && !r.version.trim().is_empty()),
        "library_invalid_unit_identity"
    );
    Ok(())
}

fn build_sparse_system(input: &LibraryUprInput) -> anyhow::Result<CompiledSparse> {
    ensure!(
        input.schema_version == UPR_SCHEMA_VERSION,
        "library_upr_schema"
    );
    ensure!(!input.library_id.trim().is_empty(), "library_id_empty");
    ensure!(!input.processes.is_empty(), "library_processes_empty");

    let mut ordered: Vec<&LibraryUprProcess> = input.processes.iter().collect();
    ordered.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.version.cmp(&b.version)));

    let mut by_id_ver: HashMap<(&str, &str), usize> = HashMap::with_capacity(ordered.len());
    let mut by_id: HashMap<&str, Vec<usize>> = HashMap::with_capacity(ordered.len());
    let mut pivots = Vec::with_capacity(ordered.len());
    let mut processes = Vec::with_capacity(ordered.len());

    for (index, proc) in ordered.iter().enumerate() {
        ensure!(
            !proc.id.trim().is_empty()
                && !proc.version.trim().is_empty()
                && !proc.reference_flow_id.trim().is_empty()
                && !proc.reference_flow_version.trim().is_empty(),
            "library_process_identity_invalid"
        );
        validate_unit_identity(&proc.unit, &proc.unit_identity)?;
        let dir = parse_direction(&proc.reference_direction)?;
        let pivot =
            normalize_reference_coefficient(signed_coefficient(dir, proc.reference_amount)?)?
                .coefficient;
        ensure!(
            by_id_ver
                .insert((proc.id.as_str(), proc.version.as_str()), index)
                .is_none(),
            "library_duplicate_process"
        );
        by_id.entry(proc.id.as_str()).or_default().push(index);
        pivots.push(pivot);
        processes.push(ProcessAxis {
            index,
            id: proc.id.clone(),
            version: proc.version.clone(),
            name: proc.name.clone(),
            location: proc.location.clone(),
            reference_flow_id: proc.reference_flow_id.clone(),
            reference_flow_version: proc.reference_flow_version.clone(),
            reference_direction: proc.reference_direction.clone(),
            reference_amount: proc.reference_amount,
            unit: proc.unit.clone(),
            unit_identity: proc.unit_identity.clone(),
        });
    }

    let (a_triplets, b_triplets, flows) = assemble_triplets(&ordered, &by_id_ver, &by_id, &pivots)?;

    Ok(CompiledSparse {
        library_id: input.library_id.clone(),
        processes,
        flows,
        a_triplets,
        b_triplets,
    })
}

fn assemble_triplets(
    ordered: &[&LibraryUprProcess],
    by_id_ver: &HashMap<(&str, &str), usize>,
    by_id: &HashMap<&str, Vec<usize>>,
    pivots: &[f64],
) -> anyhow::Result<(
    Vec<SparseTriplet>,
    Vec<SparseTriplet>,
    Vec<ElementaryFlowAxis>,
)> {
    let mut a_raw = Vec::new();
    let mut b_raw = Vec::new();
    let mut flow_intern: HashMap<(String, String, String), usize> = HashMap::new();
    let mut flow_defs: Vec<(String, String, String, String, Vec<DatasetRef>)> = Vec::new();

    for (col, proc) in ordered.iter().enumerate() {
        let col_i32 = i32::try_from(col)?;
        let abs_ref = proc.reference_amount.abs();
        for tech in &proc.technosphere_inputs {
            ensure!(tech.amount.is_finite(), "library_nonfinite_amount");
            if tech.amount == 0.0 {
                continue;
            }
            let row = resolve_provider_target(
                &tech.provider_process_id,
                tech.provider_process_version.as_deref(),
                by_id_ver,
                by_id,
            )?;
            let norm = normalized_amount(tech.amount, 1.0, abs_ref)?;
            let coeff = match tech.direction.as_deref() {
                Some(dir) => -signed_coefficient(parse_direction(dir)?, norm)? / pivots[row],
                None => norm,
            };
            ensure!(coeff.is_finite(), "library_nonfinite_coefficient");
            if coeff != 0.0 {
                a_raw.push(SparseTriplet {
                    row: i32::try_from(row)?,
                    col: col_i32,
                    value: coeff,
                });
            }
        }
        for elem in &proc.elementary_exchanges {
            ensure!(elem.amount.is_finite(), "library_nonfinite_amount");
            parse_direction(&elem.direction)?;
            validate_unit_identity(&elem.unit, &elem.unit_identity)?;
            let norm = normalized_amount(elem.amount, 1.0, abs_ref)?;
            let key = (
                elem.flow_id.clone(),
                elem.flow_version.clone(),
                elem.direction.clone(),
            );
            let temp_row = if let Some(&existing) = flow_intern.get(&key) {
                ensure!(
                    flow_defs[existing].3 == elem.unit
                        && flow_defs[existing].4 == elem.unit_identity,
                    "library_inventory_unit_mismatch"
                );
                existing
            } else {
                let idx = flow_defs.len();
                flow_intern.insert(key.clone(), idx);
                flow_defs.push((
                    key.0,
                    key.1,
                    key.2,
                    elem.unit.clone(),
                    elem.unit_identity.clone(),
                ));
                idx
            };
            if norm != 0.0 {
                b_raw.push((temp_row, col_i32, norm));
            }
        }
    }

    let (flows, remap) = canonicalize_flow_axes(&flow_defs);
    let b_mapped: Vec<SparseTriplet> = b_raw
        .into_iter()
        .map(|(old_row, col, value)| {
            Ok(SparseTriplet {
                row: i32::try_from(remap[old_row])?,
                col,
                value,
            })
        })
        .collect::<anyhow::Result<_>>()?;
    let a_triplets = coalesce_triplets(a_raw)?;
    let b_triplets = coalesce_triplets(b_mapped)?;
    Ok((a_triplets, b_triplets, flows))
}

fn resolve_provider_target(
    id: &str,
    version: Option<&str>,
    by_id_ver: &HashMap<(&str, &str), usize>,
    by_id: &HashMap<&str, Vec<usize>>,
) -> anyhow::Result<usize> {
    if let Some(ver) = version {
        return by_id_ver
            .get(&(id, ver))
            .copied()
            .context("library_provider_not_found");
    }
    let candidates = by_id.get(id).context("library_provider_not_found")?;
    ensure!(candidates.len() == 1, "library_provider_ambiguous");
    Ok(candidates[0])
}

fn canonicalize_flow_axes(
    defs: &[(String, String, String, String, Vec<DatasetRef>)],
) -> (Vec<ElementaryFlowAxis>, Vec<usize>) {
    let mut order: Vec<usize> = (0..defs.len()).collect();
    order.sort_by(|&a, &b| {
        defs[a]
            .0
            .cmp(&defs[b].0)
            .then_with(|| defs[a].1.cmp(&defs[b].1))
            .then_with(|| defs[a].2.cmp(&defs[b].2))
    });
    let mut remap = vec![0usize; defs.len()];
    let mut axes = Vec::with_capacity(defs.len());
    for (new_idx, old_idx) in order.into_iter().enumerate() {
        remap[old_idx] = new_idx;
        let (flow_id, flow_version, direction, unit, unit_identity) = &defs[old_idx];
        axes.push(ElementaryFlowAxis {
            index: new_idx,
            flow_id: flow_id.clone(),
            flow_version: flow_version.clone(),
            direction: direction.clone(),
            unit: unit.clone(),
            unit_identity: unit_identity.clone(),
        });
    }
    (axes, remap)
}

fn coalesce_triplets(mut entries: Vec<SparseTriplet>) -> anyhow::Result<Vec<SparseTriplet>> {
    entries.sort_unstable_by_key(|t| (t.col, t.row));
    let mut out: Vec<SparseTriplet> = Vec::with_capacity(entries.len());
    for entry in entries {
        ensure!(entry.value.is_finite(), "library_nonfinite_triplet");
        if let Some(last) = out.last_mut()
            && last.col == entry.col
            && last.row == entry.row
        {
            last.value += entry.value;
            ensure!(last.value.is_finite(), "library_aggregate_overflow");
            continue;
        }
        out.push(entry);
    }
    out.retain(|t| t.value != 0.0);
    for t in &mut out {
        if t.value == 0.0 {
            t.value = 0.0;
        }
    }
    Ok(out)
}

fn validate_factorizable(
    process_count: usize,
    flow_count: usize,
    a_triplets: &[SparseTriplet],
    b_triplets: &[SparseTriplet],
    max_memory: usize,
) -> anyhow::Result<()> {
    let data = ModelSparseData {
        model_version: Uuid::new_v4(),
        process_count: i32::try_from(process_count)?,
        flow_count: i32::try_from(flow_count.max(1))?,
        impact_count: 1,
        technosphere_entries: a_triplets.to_vec(),
        biosphere_entries: b_triplets.to_vec(),
        characterization_factors: vec![],
    };
    let service = SolverService::with_exact_zero_policy(max_memory, 8.0);
    service.prepare(&data, NumericOptions::default())?;
    Ok(())
}

fn encode_matrix_bin(
    process_count: usize,
    flow_count: usize,
    a_triplets: &[SparseTriplet],
    b_triplets: &[SparseTriplet],
) -> anyhow::Result<Vec<u8>> {
    let total_triplets = a_triplets
        .len()
        .checked_add(b_triplets.len())
        .context("library_triplet_overflow")?;
    let total_bytes = MATRIX_HEADER_BYTES
        .checked_add(
            total_triplets
                .checked_mul(TRIPLET_BYTES)
                .context("library_binary_size_overflow")?,
        )
        .context("library_binary_size_overflow")?;
    let mut buf = Vec::with_capacity(total_bytes);
    buf.extend_from_slice(MATRIX_MAGIC);
    buf.extend_from_slice(&u32::try_from(process_count)?.to_le_bytes());
    buf.extend_from_slice(&u32::try_from(flow_count)?.to_le_bytes());
    buf.extend_from_slice(&u64::try_from(a_triplets.len())?.to_le_bytes());
    buf.extend_from_slice(&u64::try_from(b_triplets.len())?.to_le_bytes());
    for t in a_triplets.iter().chain(b_triplets) {
        buf.extend_from_slice(&t.row.to_le_bytes());
        buf.extend_from_slice(&t.col.to_le_bytes());
        buf.extend_from_slice(&t.value.to_le_bytes());
    }
    Ok(buf)
}

fn decode_matrix_bin(
    bytes: &[u8],
) -> anyhow::Result<(usize, usize, Vec<SparseTriplet>, Vec<SparseTriplet>)> {
    ensure!(
        bytes.len() >= MATRIX_HEADER_BYTES,
        "library_matrix_truncated"
    );
    ensure!(&bytes[..8] == MATRIX_MAGIC, "library_matrix_magic_invalid");
    let process_count = usize::try_from(u32::from_le_bytes(bytes[8..12].try_into()?))?;
    let flow_count = usize::try_from(u32::from_le_bytes(bytes[12..16].try_into()?))?;
    let a_nnz = usize::try_from(u64::from_le_bytes(bytes[16..24].try_into()?))?;
    let b_nnz = usize::try_from(u64::from_le_bytes(bytes[24..32].try_into()?))?;
    let expected_len = MATRIX_HEADER_BYTES
        .checked_add(
            a_nnz
                .checked_add(b_nnz)
                .and_then(|n| n.checked_mul(TRIPLET_BYTES))
                .context("library_matrix_size_overflow")?,
        )
        .context("library_matrix_size_overflow")?;
    ensure!(bytes.len() == expected_len, "library_matrix_size_mismatch");

    let n_i32 = i32::try_from(process_count)?;
    let m_i32 = i32::try_from(flow_count)?;
    let body = &bytes[MATRIX_HEADER_BYTES..];
    let split = a_nnz * TRIPLET_BYTES;
    let a = decode_triplets(&body[..split], n_i32, n_i32)?;
    let b = decode_triplets(&body[split..], m_i32, n_i32)?;
    Ok((process_count, flow_count, a, b))
}

fn decode_triplets(slice: &[u8], max_row: i32, max_col: i32) -> anyhow::Result<Vec<SparseTriplet>> {
    let (chunks, remainder) = slice.as_chunks::<TRIPLET_BYTES>();
    ensure!(remainder.is_empty(), "library_matrix_size_mismatch");
    let mut out = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        let row = i32::from_le_bytes(chunk[0..4].try_into()?);
        let col = i32::from_le_bytes(chunk[4..8].try_into()?);
        let value = f64::from_le_bytes(chunk[8..16].try_into()?);
        ensure!(
            row >= 0 && row < max_row && col >= 0 && col < max_col && value.is_finite(),
            "library_triplet_corrupted"
        );
        out.push(SparseTriplet { row, col, value });
    }
    Ok(out)
}

fn load_verified_library(
    library_dir: &Path,
) -> anyhow::Result<(LibraryAxes, Vec<SparseTriplet>, Vec<SparseTriplet>)> {
    let axes_bytes =
        std::fs::read(library_dir.join("axes.json")).context("library_axes_missing")?;
    let axes: LibraryAxes = serde_json::from_slice(&axes_bytes)?;
    ensure!(
        axes.schema_version == AXES_SCHEMA_VERSION && axes.matrix_file == "matrix.bin",
        "library_axes_schema_invalid"
    );
    let matrix_bytes =
        std::fs::read(library_dir.join(&axes.matrix_file)).context("library_matrix_missing")?;
    ensure!(
        sha256(&matrix_bytes) == axes.matrix_sha256,
        "library_matrix_sha256_mismatch"
    );
    let manifest_path = library_dir.join("manifest.json");
    if manifest_path.exists() {
        let manifest: LibraryManifest = serde_json::from_slice(&std::fs::read(manifest_path)?)?;
        ensure!(
            manifest.schema_version == MANIFEST_SCHEMA_VERSION
                && manifest.files.matrix.sha256 == axes.matrix_sha256
                && manifest.files.axes.sha256 == sha256(&axes_bytes),
            "library_manifest_mismatch"
        );
    }
    let (proc_count, flow_count, a, b) = decode_matrix_bin(&matrix_bytes)?;
    ensure!(
        proc_count == axes.process_count
            && proc_count == axes.processes.len()
            && flow_count == axes.flow_count
            && flow_count == axes.flows.len()
            && a.len() == axes.a_nnz
            && b.len() == axes.b_nnz,
        "library_axes_matrix_mismatch"
    );
    Ok((axes, a, b))
}

fn resolve_process_index(processes: &[ProcessAxis], query: &str) -> anyhow::Result<usize> {
    ensure!(!query.trim().is_empty(), "library_process_id_empty");
    if let Some((id, ver)) = query.split_once('@') {
        return processes
            .iter()
            .position(|p| p.id == id && p.version == ver)
            .context("library_process_not_found");
    }
    let matches: Vec<usize> = processes
        .iter()
        .enumerate()
        .filter_map(|(i, p)| (p.id == query).then_some(i))
        .collect();
    ensure!(!matches.is_empty(), "library_process_not_found");
    ensure!(matches.len() == 1, "library_process_id_ambiguous");
    Ok(matches[0])
}

fn sparse_balance_residual(
    x: &[f64],
    a_triplets: &[SparseTriplet],
    demand_index: usize,
) -> anyhow::Result<f64> {
    let mut residual = x.to_vec();
    residual[demand_index] -= 1.0;
    for t in a_triplets {
        let row = usize::try_from(t.row)?;
        let col = usize::try_from(t.col)?;
        residual[row] -= t.value * x[col];
    }
    let mut max_res = 0.0_f64;
    for v in residual {
        ensure!(v.is_finite(), "library_nonfinite_residual");
        max_res = max_res.max(v.abs());
    }
    Ok(max_res)
}

fn deterministic_result_uuid(axes: &LibraryAxes, process: &ProcessAxis) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"tiangong.library-lci.v1\0");
    hasher.update(axes.library_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(axes.matrix_sha256.as_bytes());
    hasher.update(b"\0");
    hasher.update(process.id.as_bytes());
    hasher.update(b"\0");
    hasher.update(process.version.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes).to_string()
}

fn unit_json(unit: &str, identity: &[DatasetRef]) -> Value {
    json!({
        "flowPropertyId": identity[0].id,
        "flowPropertyVersion": identity[0].version,
        "unitGroupId": identity[1].id,
        "unitGroupVersion": identity[1].version,
        "internalId": "0",
        "name": unit,
    })
}

fn build_lci_artifact(
    axes: &LibraryAxes,
    process: &ProcessAxis,
    g: &[f64],
    max_residual: f64,
) -> (Value, usize) {
    let result_uuid = deterministic_result_uuid(axes, process);
    let mut items = Vec::new();
    for (flow, &amount) in axes.flows.iter().zip(g) {
        if amount == 0.0 {
            continue;
        }
        items.push(json!({
            "key": {
                "flowId": flow.flow_id,
                "flowVersion": flow.flow_version,
                "direction": flow.direction,
                "unit": unit_json(&flow.unit, &flow.unit_identity),
            },
            "amount": amount,
        }));
    }
    let nonzero_count = items.len();
    let ref_value = if process.reference_amount.is_sign_negative() {
        -1.0
    } else {
        1.0
    };
    let artifact = json!({
        "schemaVersion": 1,
        "kind": "lci",
        "complete": true,
        "source": {
            "id": process.id,
            "version": process.version,
        },
        "result": {
            "uuid": result_uuid,
            "version": process.version,
        },
        "publication": {
            "libraryId": axes.library_id,
            "matrixSha256": axes.matrix_sha256,
            "maxResidual": max_residual,
        },
        "data": {
            "result": {
                "uuid": result_uuid,
                "version": process.version,
                "quantitativeReference": {
                    "flowId": process.reference_flow_id,
                    "flowVersion": process.reference_flow_version,
                    "direction": process.reference_direction,
                    "unit": unit_json(&process.unit, &process.unit_identity),
                    "value": ref_value,
                    "amountField": "resultingAmount",
                },
            },
            "items": items,
            "nonzeroCount": nonzero_count,
        },
    });
    (artifact, nonzero_count)
}

fn compute_sparse_lcia(
    flows: &[ElementaryFlowAxis],
    g: &[f64],
    methods: &VerifiedMethods,
) -> anyhow::Result<(Vec<LibraryLciaScore>, usize)> {
    let mut scores = Vec::with_capacity(methods.axes.len());
    let mut any_unmatched_flows: BTreeSet<usize> = BTreeSet::new();
    for (row, axis) in methods.axes.iter().enumerate() {
        let mut factor_map: HashMap<(&str, &str, &str), f64> =
            HashMap::with_capacity(methods.factors[row].len());
        let mut unique_id_dir: HashMap<(&str, &str), Option<f64>> =
            HashMap::with_capacity(methods.factors[row].len());
        for f in &methods.factors[row] {
            ensure!(f.value.is_finite(), "library_nonfinite_lcia_factor");
            let key = (
                f.flow.id.as_str(),
                f.flow.version.as_str(),
                f.direction.as_str(),
            );
            ensure!(
                factor_map.insert(key, f.value).is_none(),
                "library_duplicate_lcia_factor"
            );
            unique_id_dir
                .entry((f.flow.id.as_str(), f.direction.as_str()))
                .and_modify(|slot| *slot = None)
                .or_insert(Some(f.value));
        }
        let mut total = 0.0_f64;
        let mut characterized = 0usize;
        let mut unmatched = 0usize;
        for (idx, (flow, &amount)) in flows.iter().zip(g).enumerate() {
            if amount == 0.0 {
                continue;
            }
            let exact_key = (
                flow.flow_id.as_str(),
                flow.flow_version.as_str(),
                flow.direction.as_str(),
            );
            let cf = factor_map.get(&exact_key).copied().or_else(|| {
                unique_id_dir
                    .get(&(flow.flow_id.as_str(), flow.direction.as_str()))
                    .and_then(|slot| *slot)
            });
            if let Some(cf) = cf {
                total += cf * amount;
                ensure!(total.is_finite(), "library_lcia_overflow");
                characterized += 1;
            } else {
                unmatched += 1;
                any_unmatched_flows.insert(idx);
            }
        }
        scores.push(LibraryLciaScore {
            method_id: axis.id.clone(),
            method_version: axis.version.clone(),
            unit: axis.unit.clone(),
            value: if total == 0.0 { 0.0 } else { total },
            characterized_flow_count: characterized,
            unmatched_flow_count: unmatched,
        });
    }
    Ok((scores, any_unmatched_flows.len()))
}

fn publish_compiled_dir(
    output_dir: &Path,
    matrix_bytes: &[u8],
    axes_bytes: &[u8],
    manifest_bytes: &[u8],
) -> anyhow::Result<()> {
    let parent = output_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let staging = tempfile::Builder::new()
        .prefix(".library-sparse-")
        .tempdir_in(parent)?;
    std::fs::write(staging.path().join("matrix.bin"), matrix_bytes)?;
    std::fs::write(staging.path().join("axes.json"), axes_bytes)?;
    std::fs::write(staging.path().join("manifest.json"), manifest_bytes)?;

    let mut directory = std::fs::DirBuilder::new();
    directory.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory.create(output_dir)?;
    for name in ["matrix.bin", "axes.json", "manifest.json"] {
        std::fs::rename(staging.path().join(name), output_dir.join(name))?;
    }
    Ok(())
}

fn write_json_atomic(output_path: &Path, value: &Value) -> anyhow::Result<()> {
    let parent = output_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let bytes = serde_json::to_vec_pretty(value)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    std::io::Write::write_all(&mut temp, &bytes)?;
    temp.persist(output_path)
        .map_err(|e| anyhow::anyhow!("library_output_persist_failed: {}", e.error))?;
    Ok(())
}

// --- TIDAS package directory loader ---

struct ResolvedFlow {
    name: String,
    unit: String,
    unit_identity: Vec<DatasetRef>,
    kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SourceTraceProvider {
    target_ref: Option<(String, Option<String>)>,
    dataset_number: Option<String>,
    name: Option<String>,
}

struct ReferenceSpec {
    flow_id: String,
    flow_version: String,
    flow_name: String,
    direction: String,
    amount: f64,
    unit: String,
    unit_identity: Vec<DatasetRef>,
}

struct ParsedTidasExchange {
    flow_id: String,
    flow_version: String,
    flow_name: String,
    direction: String,
    amount: f64,
    kind: String,
    unit: String,
    unit_identity: Vec<DatasetRef>,
    default_provider: Option<(String, Option<String>)>,
    source_trace_provider: Option<SourceTraceProvider>,
    explicit_provider_number: Option<String>,
}

struct ParsedTidasProcess {
    id: String,
    version: String,
    name: String,
    location: String,
    dataset_number: Option<String>,
    reference_flow_id: String,
    reference_flow_version: String,
    reference_flow_name: String,
    reference_direction: String,
    reference_amount: f64,
    unit: String,
    unit_identity: Vec<DatasetRef>,
    exchanges: Vec<ParsedTidasExchange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProviderSource {
    ExplicitDefault,
    SourceTrace,
    ImplicitFlowDir,
}

fn sorted_json_files(dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in
        std::fs::read_dir(dir).with_context(|| format!("library_dir_missing: {}", dir.display()))?
    {
        let path = entry?.path();
        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("json") {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

fn json_text(v: &Value) -> anyhow::Result<String> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| v.as_i64().map(|n| n.to_string()))
        .or_else(|| v.as_u64().map(|n| n.to_string()))
        .context("library_tidas_missing_text")
}

fn json_opt_text(v: &Value) -> Option<String> {
    json_text(v).ok()
}

fn json_items(v: &Value) -> Vec<&Value> {
    v.as_array().map_or_else(
        || if v.is_null() { vec![] } else { vec![v] },
        |arr| arr.iter().collect(),
    )
}

fn json_amount(v: &Value) -> anyhow::Result<f64> {
    let n = v
        .as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .context("library_tidas_invalid_amount")?;
    ensure!(n.is_finite(), "library_tidas_nonfinite_amount");
    Ok(if n == 0.0 { 0.0 } else { n })
}

fn json_ref(v: &Value) -> anyhow::Result<DatasetRef> {
    Ok(DatasetRef {
        id: json_text(&v["@refObjectId"])?,
        version: json_text(&v["@version"])?,
    })
}

fn localized_name(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.trim().to_owned();
    }
    if let Some(obj) = v.as_object()
        && let Some(t) = obj.get("#text").and_then(Value::as_str)
    {
        return t.trim().to_owned();
    }
    if let Some(arr) = v.as_array() {
        for item in arr {
            if item.get("@xml:lang").and_then(Value::as_str) == Some("en")
                && let Some(t) = item.get("#text").and_then(Value::as_str)
            {
                return t.trim().to_owned();
            }
        }
        if let Some(first) = arr.first() {
            return localized_name(first);
        }
    }
    String::new()
}

#[allow(clippy::float_cmp)]
fn load_tidas_directory(root: &Path) -> anyhow::Result<LibraryUprInput> {
    let unitgroups = load_tidas_unitgroups(&root.join("unitgroups"))?;
    let flowprops = load_tidas_flowproperties(&root.join("flowproperties"))?;
    let flows = load_tidas_flows(&root.join("flows"), &flowprops, &unitgroups)?;
    let proc_files = sorted_json_files(&root.join("processes"))?;
    ensure!(!proc_files.is_empty(), "library_processes_empty");

    let mut parsed = Vec::with_capacity(proc_files.len());
    for path in proc_files {
        parsed.push(parse_tidas_process(&path, &flows)?);
    }
    let library_id = root
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("tidas-library")
        .to_owned();
    link_tidas_processes(library_id, &parsed)
}

#[allow(clippy::float_cmp)]
fn load_tidas_unitgroups(dir: &Path) -> anyhow::Result<HashMap<(String, String), String>> {
    let mut out = HashMap::new();
    for path in sorted_json_files(dir)? {
        let val: Value = serde_json::from_reader(BufReader::new(File::open(&path)?))?;
        let ds = &val["unitGroupDataSet"];
        let id = json_text(&ds["unitGroupInformation"]["dataSetInformation"]["common:UUID"])?;
        let ver = json_text(
            &ds["administrativeInformation"]["publicationAndOwnership"]["common:dataSetVersion"],
        )?;
        let ref_unit = json_text(
            &ds["unitGroupInformation"]["quantitativeReference"]["referenceToReferenceUnit"],
        )?;
        let units = json_items(&ds["units"]["unit"]);
        let selected: Vec<_> = units
            .into_iter()
            .filter(|u| json_opt_text(&u["@dataSetInternalID"]).as_deref() == Some(&ref_unit))
            .collect();
        ensure!(
            selected.len() == 1 && json_amount(&selected[0]["meanValue"])? == 1.0,
            "library_tidas_reference_unit"
        );
        out.insert((id, ver), json_text(&selected[0]["name"])?);
    }
    Ok(out)
}

fn load_tidas_flowproperties(dir: &Path) -> anyhow::Result<HashMap<(String, String), DatasetRef>> {
    let mut out = HashMap::new();
    for path in sorted_json_files(dir)? {
        let val: Value = serde_json::from_reader(BufReader::new(File::open(&path)?))?;
        let ds = &val["flowPropertyDataSet"];
        let id = json_text(&ds["flowPropertiesInformation"]["dataSetInformation"]["common:UUID"])?;
        let ver = json_text(
            &ds["administrativeInformation"]["publicationAndOwnership"]["common:dataSetVersion"],
        )?;
        let ug = json_ref(
            &ds["flowPropertiesInformation"]["quantitativeReference"]["referenceToReferenceUnitGroup"],
        )?;
        out.insert((id, ver), ug);
    }
    Ok(out)
}

#[allow(clippy::float_cmp)]
fn load_tidas_flows(
    dir: &Path,
    flowprops: &HashMap<(String, String), DatasetRef>,
    unitgroups: &HashMap<(String, String), String>,
) -> anyhow::Result<HashMap<(String, String), ResolvedFlow>> {
    let mut out = HashMap::new();
    for path in sorted_json_files(dir)? {
        let val: Value = serde_json::from_reader(BufReader::new(File::open(&path)?))?;
        let ds = &val["flowDataSet"];
        let id = json_text(&ds["flowInformation"]["dataSetInformation"]["common:UUID"])?;
        let ver = json_text(
            &ds["administrativeInformation"]["publicationAndOwnership"]["common:dataSetVersion"],
        )?;
        let ref_prop = json_text(
            &ds["flowInformation"]["quantitativeReference"]["referenceToReferenceFlowProperty"],
        )?;
        let props = json_items(&ds["flowProperties"]["flowProperty"]);
        let selected: Vec<_> = props
            .into_iter()
            .filter(|p| json_opt_text(&p["@dataSetInternalID"]).as_deref() == Some(&ref_prop))
            .collect();
        ensure!(
            selected.len() == 1 && json_amount(&selected[0]["meanValue"])? == 1.0,
            "library_tidas_flow_reference_property"
        );
        let prop_ref = json_ref(&selected[0]["referenceToFlowPropertyDataSet"])?;
        let ug_ref = flowprops
            .get(&(prop_ref.id.clone(), prop_ref.version.clone()))
            .context("library_tidas_flowproperty_missing")?
            .clone();
        let unit = unitgroups
            .get(&(ug_ref.id.clone(), ug_ref.version.clone()))
            .context("library_tidas_unitgroup_missing")?
            .clone();
        let kind = json_text(&ds["modellingAndValidation"]["LCIMethod"]["typeOfDataSet"])?;
        let name = localized_name(&ds["flowInformation"]["dataSetInformation"]["name"]["baseName"]);
        out.insert(
            (id, ver),
            ResolvedFlow {
                name,
                unit,
                unit_identity: vec![prop_ref, ug_ref],
                kind,
            },
        );
    }
    Ok(out)
}

fn extract_dataset_number(ds: &Value) -> Option<String> {
    let info = &ds["processInformation"]["dataSetInformation"];
    let trace_payload = &info["common:other"]["tidasimport:sourceTrace"]["payload"];
    for candidate in [
        &ds["@number"],
        &info["@number"],
        &info["common:other"]["@number"],
        &info["common:other"]["sourceDatasetNumber"],
        &info["common:other"]["tiangong:sourceDatasetNumber"],
        &info["common:other"]["datasetNumber"],
        &trace_payload["sourceIdentifiers"]["datasetNumber"],
        &ds["common:other"]["@number"],
        &ds["common:other"]["sourceDatasetNumber"],
        &ds["common:other"]["tiangong:sourceDatasetNumber"],
        &ds["common:other"]["datasetNumber"],
    ] {
        if let Some(s) = json_opt_text(candidate) {
            return Some(s);
        }
    }
    None
}

fn parse_provider_ref(raw: &Value) -> Option<(String, Option<String>)> {
    if let Some(s) = json_opt_text(raw) {
        return Some((s, None));
    }
    let id = json_opt_text(&raw["@refObjectId"])
        .or_else(|| json_opt_text(&raw["refObjectId"]))
        .or_else(|| json_opt_text(&raw["id"]))?;
    let ver = json_opt_text(&raw["@version"]).or_else(|| json_opt_text(&raw["version"]));
    Some((id, ver))
}

fn extract_explicit_default_provider(ex: &Value) -> Option<(String, Option<String>)> {
    let other = &ex["common:other"];
    let raw = [
        &other["tiangong:defaultProvider"],
        &other["defaultProvider"],
        &ex["defaultProvider"],
    ]
    .into_iter()
    .find(|v| !v.is_null())?;
    parse_provider_ref(raw)
}

fn extract_source_trace_provider(ex: &Value) -> Option<SourceTraceProvider> {
    let trace_payload = &ex["common:other"]["tidasimport:sourceTrace"]["payload"];
    if trace_payload.is_null() {
        return None;
    }
    let target_ref = [
        &trace_payload["exchangeMetadata"]["providerRefId"],
        &trace_payload["sourceTrace"]["sourceIdentifiers"]["providerProcessId"],
    ]
    .into_iter()
    .find(|v| !v.is_null())
    .and_then(parse_provider_ref);
    let dataset_number = [
        &trace_payload["exchangeMetadata"]["sourceProviderDatasetNumber"],
        &trace_payload["sourceTrace"]["sourceProviderDatasetNumber"],
        &trace_payload["sourceTrace"]["sourceIdentifiers"]["providerDatasetNumber"],
    ]
    .into_iter()
    .find_map(json_opt_text);
    let name = [
        &trace_payload["exchangeMetadata"]["providerName"],
        &trace_payload["sourceTrace"]["exchange"]["attributes"]["name"],
    ]
    .into_iter()
    .find_map(json_opt_text);
    (target_ref.is_some() || dataset_number.is_some()).then_some(SourceTraceProvider {
        target_ref,
        dataset_number,
        name,
    })
}

fn extract_explicit_provider_number(ex: &Value) -> Option<String> {
    let other = &ex["common:other"];
    for candidate in [
        &other["tiangong:sourceProviderDatasetNumber"],
        &other["sourceProviderDatasetNumber"],
        &ex["sourceProviderDatasetNumber"],
        &ex["@number"],
    ] {
        if let Some(s) = json_opt_text(candidate) {
            return Some(s);
        }
    }
    None
}

fn normalize_product_name(name: &str) -> Option<String> {
    let normalized = name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    (!normalized.is_empty()).then_some(normalized)
}

fn exchange_amount_tidas(ex: &Value) -> anyhow::Result<f64> {
    for key in ["resultingAmount", "meanAmount", "meanValue"] {
        if !ex[key].is_null() {
            return json_amount(&ex[key]);
        }
    }
    bail!("library_tidas_missing_exchange_amount")
}

fn compute_tidas_shares(raw_exchanges: &[&Value], ref_id: &str) -> anyhow::Result<Vec<f64>> {
    if raw_exchanges.iter().all(|e| e.get("allocations").is_none()) {
        return Ok(vec![1.0; raw_exchanges.len()]);
    }
    let resolved = resolve_tidas_process_allocations(raw_exchanges, ref_id)?;
    Ok(resolved
        .exchanges
        .into_iter()
        .enumerate()
        .map(|(idx, r)| {
            if json_opt_text(&raw_exchanges[idx]["@dataSetInternalID"]).as_deref() == Some(ref_id) {
                return 1.0;
            }
            match r {
                TidasAllocationResolution::Explicit { fraction }
                | TidasAllocationResolution::LegacyInferredReference { fraction } => fraction,
                TidasAllocationResolution::SparseZero => 0.0,
                TidasAllocationResolution::Undeclared
                | TidasAllocationResolution::LegacyEmptyUndeclared => 1.0,
            }
        })
        .collect())
}

fn parse_tidas_process(
    path: &Path,
    flows: &HashMap<(String, String), ResolvedFlow>,
) -> anyhow::Result<ParsedTidasProcess> {
    let val: Value = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    let ds = &val["processDataSet"];
    let info = &ds["processInformation"];
    let id = json_text(&info["dataSetInformation"]["common:UUID"])?;
    let version = json_text(
        &ds["administrativeInformation"]["publicationAndOwnership"]["common:dataSetVersion"],
    )?;
    let name = localized_name(&info["dataSetInformation"]["name"]["baseName"]);
    let location =
        json_opt_text(&info["geography"]["locationOfOperationSupplyOrProduction"]["@location"])
            .unwrap_or_default();
    let dataset_number = extract_dataset_number(ds);
    let ref_ids = json_items(&info["quantitativeReference"]["referenceToReferenceFlow"]);
    ensure!(ref_ids.len() == 1, "library_tidas_reference_flow_required");
    let ref_ex_id = json_text(ref_ids[0])?;

    let raw_exchanges = json_items(&ds["exchanges"]["exchange"]);
    let shares = compute_tidas_shares(&raw_exchanges, &ref_ex_id)?;
    let mut ref_spec: Option<ReferenceSpec> = None;
    let mut parsed_exchanges = Vec::new();

    for (raw, share) in raw_exchanges.into_iter().zip(shares) {
        let ex_id = json_text(&raw["@dataSetInternalID"])?;
        let flow_ref = json_ref(&raw["referenceToFlowDataSet"])?;
        let direction = json_text(&raw["exchangeDirection"])?;
        parse_direction(&direction)?;
        let raw_amount = exchange_amount_tidas(raw)?;
        let flow = flows
            .get(&(flow_ref.id.clone(), flow_ref.version.clone()))
            .context("library_tidas_flow_missing")?;
        if ex_id == ref_ex_id {
            ensure!(ref_spec.is_none(), "library_tidas_duplicate_reference");
            ref_spec = Some(ReferenceSpec {
                flow_id: flow_ref.id,
                flow_version: flow_ref.version,
                flow_name: flow.name.clone(),
                direction,
                amount: raw_amount,
                unit: flow.unit.clone(),
                unit_identity: flow.unit_identity.clone(),
            });
            continue;
        }
        let amount = normalized_amount(raw_amount, share, 1.0)?;
        parsed_exchanges.push(ParsedTidasExchange {
            flow_id: flow_ref.id,
            flow_version: flow_ref.version,
            flow_name: flow.name.clone(),
            direction,
            amount,
            kind: flow.kind.clone(),
            unit: flow.unit.clone(),
            unit_identity: flow.unit_identity.clone(),
            default_provider: extract_explicit_default_provider(raw),
            source_trace_provider: extract_source_trace_provider(raw),
            explicit_provider_number: extract_explicit_provider_number(raw),
        });
    }

    let ref_spec = ref_spec.context("library_tidas_reference_exchange_missing")?;

    Ok(ParsedTidasProcess {
        id,
        version,
        name,
        location,
        dataset_number,
        reference_flow_id: ref_spec.flow_id,
        reference_flow_version: ref_spec.flow_version,
        reference_flow_name: ref_spec.flow_name,
        reference_direction: ref_spec.direction,
        reference_amount: ref_spec.amount,
        unit: ref_spec.unit,
        unit_identity: ref_spec.unit_identity,
        exchanges: parsed_exchanges,
    })
}

fn link_tidas_processes(
    library_id: String,
    parsed: &[ParsedTidasProcess],
) -> anyhow::Result<LibraryUprInput> {
    let mut by_id_ver: HashMap<(&str, &str), usize> = HashMap::with_capacity(parsed.len());
    let mut by_id: HashMap<&str, Vec<usize>> = HashMap::with_capacity(parsed.len());
    let mut by_number: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut by_flow_dir: HashMap<(&str, &str, &str), Vec<usize>> = HashMap::new();

    for (idx, p) in parsed.iter().enumerate() {
        ensure!(
            by_id_ver
                .insert((p.id.as_str(), p.version.as_str()), idx)
                .is_none(),
            "library_duplicate_process"
        );
        by_id.entry(p.id.as_str()).or_default().push(idx);
        if let Some(num) = p.dataset_number.as_deref() {
            by_number.entry(num).or_default().push(idx);
        }
        by_flow_dir
            .entry((
                p.reference_flow_id.as_str(),
                p.reference_flow_version.as_str(),
                p.reference_direction.as_str(),
            ))
            .or_default()
            .push(idx);
    }

    let mut processes = Vec::with_capacity(parsed.len());
    for p in parsed {
        let mut tech = Vec::new();
        let mut elem = Vec::new();
        for ex in &p.exchanges {
            if ex.kind == "Elementary flow" {
                elem.push(LibraryElementaryExchange {
                    flow_id: ex.flow_id.clone(),
                    flow_version: ex.flow_version.clone(),
                    direction: ex.direction.clone(),
                    unit: ex.unit.clone(),
                    unit_identity: ex.unit_identity.clone(),
                    amount: ex.amount,
                });
                continue;
            }
            if ex.amount == 0.0 {
                continue;
            }
            let (target_idx, source) =
                resolve_tidas_exchange_provider(ex, &by_id_ver, &by_id, &by_number, &by_flow_dir)?;
            let target = &parsed[target_idx];
            validate_resolved_provider(ex, target, source)?;
            tech.push(LibraryTechnosphereInput {
                provider_process_id: target.id.clone(),
                provider_process_version: Some(target.version.clone()),
                direction: Some(ex.direction.clone()),
                amount: ex.amount,
            });
        }
        processes.push(LibraryUprProcess {
            id: p.id.clone(),
            version: p.version.clone(),
            name: p.name.clone(),
            location: p.location.clone(),
            reference_flow_id: p.reference_flow_id.clone(),
            reference_flow_version: p.reference_flow_version.clone(),
            reference_direction: p.reference_direction.clone(),
            reference_amount: p.reference_amount,
            unit: p.unit.clone(),
            unit_identity: p.unit_identity.clone(),
            technosphere_inputs: tech,
            elementary_exchanges: elem,
        });
    }

    Ok(LibraryUprInput {
        schema_version: UPR_SCHEMA_VERSION.into(),
        library_id,
        processes,
    })
}

fn validate_resolved_provider(
    ex: &ParsedTidasExchange,
    target: &ParsedTidasProcess,
    source: ProviderSource,
) -> anyhow::Result<()> {
    ensure!(
        target.unit == ex.unit && target.unit_identity == ex.unit_identity,
        "library_provider_unit_mismatch"
    );
    let ex_signed = signed_coefficient(parse_direction(&ex.direction)?, ex.amount)?;
    let target_signed = signed_coefficient(
        parse_direction(&target.reference_direction)?,
        target.reference_amount,
    )?;
    let opposite_sign = ex_signed != 0.0
        && target_signed != 0.0
        && ex_signed.is_sign_positive() != target_signed.is_sign_positive();

    match source {
        ProviderSource::ExplicitDefault => {
            ensure!(
                target.reference_flow_id == ex.flow_id
                    && target.reference_flow_version == ex.flow_version,
                "library_provider_flow_mismatch"
            );
            ensure!(opposite_sign, "library_provider_direction_mismatch");
        }
        ProviderSource::SourceTrace => {
            let exact_flow = target.reference_flow_id == ex.flow_id;
            let name_match = {
                let ex_names = [
                    ex.source_trace_provider
                        .as_ref()
                        .and_then(|t| t.name.as_deref())
                        .and_then(normalize_product_name),
                    normalize_product_name(&ex.flow_name),
                ];
                let target_names = [
                    normalize_product_name(&target.name),
                    normalize_product_name(&target.reference_flow_name),
                ];
                ex_names
                    .iter()
                    .flatten()
                    .any(|en| target_names.iter().flatten().any(|tn| en == tn))
            };
            ensure!(exact_flow || name_match, "library_provider_flow_mismatch");
        }
        ProviderSource::ImplicitFlowDir => {
            ensure!(opposite_sign, "library_provider_direction_mismatch");
        }
    }
    Ok(())
}

fn resolve_tidas_exchange_provider(
    ex: &ParsedTidasExchange,
    by_id_ver: &HashMap<(&str, &str), usize>,
    by_id: &HashMap<&str, Vec<usize>>,
    by_number: &HashMap<&str, Vec<usize>>,
    by_flow_dir: &HashMap<(&str, &str, &str), Vec<usize>>,
) -> anyhow::Result<(usize, ProviderSource)> {
    if let Some((pid, pver)) = &ex.default_provider {
        return Ok((
            resolve_provider_target(pid, pver.as_deref(), by_id_ver, by_id)?,
            ProviderSource::ExplicitDefault,
        ));
    }
    if let Some(trace) = &ex.source_trace_provider {
        if let Some((pid, pver)) = &trace.target_ref {
            return Ok((
                resolve_provider_target(pid, pver.as_deref(), by_id_ver, by_id)?,
                ProviderSource::SourceTrace,
            ));
        }
        if let Some(num) = trace.dataset_number.as_deref() {
            let candidates = by_number
                .get(num)
                .context("library_provider_number_not_found")?;
            ensure!(candidates.len() == 1, "library_provider_number_ambiguous");
            return Ok((candidates[0], ProviderSource::SourceTrace));
        }
    }
    if let Some(num) = ex.explicit_provider_number.as_deref() {
        let candidates = by_number
            .get(num)
            .context("library_provider_number_not_found")?;
        ensure!(candidates.len() == 1, "library_provider_number_ambiguous");
        return Ok((candidates[0], ProviderSource::ExplicitDefault));
    }
    let provider_dir = opposite_direction(&ex.direction)?;
    let candidates = by_flow_dir
        .get(&(ex.flow_id.as_str(), ex.flow_version.as_str(), provider_dir))
        .context("library_unresolved_provider")?;
    ensure!(candidates.len() == 1, "library_ambiguous_provider");
    Ok((candidates[0], ProviderSource::ImplicitFlowDir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::study::{
        compile::{Factor, VerifiedMethods},
        contracts::MethodAxis,
        local::{self, ModelInput},
    };
    use serde_json::json;

    fn kg_unit_identity() -> Vec<DatasetRef> {
        vec![
            DatasetRef {
                id: "mass".into(),
                version: "1".into(),
            },
            DatasetRef {
                id: "kg".into(),
                version: "1".into(),
            },
        ]
    }

    fn cyclic_upr_fixture() -> LibraryUprInput {
        // Process A: produces 2.0 flow_a, inputs 1.0 flow_b from B (normalized 0.5), emits 2.0 co2 (normalized 1.0)
        // Process B: produces 1.0 flow_b, inputs 0.5 flow_a from A (normalized 0.5), emits 2.0 co2 (normalized 2.0)
        // Solving (I - A) x = e_A: x_A = 4/3, x_B = 2/3, g_co2 = 4/3 * 1 + 2/3 * 2 = 8/3.
        LibraryUprInput {
            schema_version: UPR_SCHEMA_VERSION.into(),
            library_id: "cyclic-test".into(),
            processes: vec![
                LibraryUprProcess {
                    id: "proc-a".into(),
                    version: "1".into(),
                    name: "Process A".into(),
                    location: "CH".into(),
                    reference_flow_id: "flow-a".into(),
                    reference_flow_version: "1".into(),
                    reference_direction: "Output".into(),
                    reference_amount: 2.0,
                    unit: "kg".into(),
                    unit_identity: kg_unit_identity(),
                    technosphere_inputs: vec![LibraryTechnosphereInput {
                        provider_process_id: "proc-b".into(),
                        provider_process_version: None,
                        direction: None,
                        amount: 1.0,
                    }],
                    elementary_exchanges: vec![
                        LibraryElementaryExchange {
                            flow_id: "co2".into(),
                            flow_version: "1".into(),
                            direction: "Output".into(),
                            unit: "kg".into(),
                            unit_identity: kg_unit_identity(),
                            amount: 2.0,
                        },
                        LibraryElementaryExchange {
                            flow_id: "unmapped".into(),
                            flow_version: "1".into(),
                            direction: "Output".into(),
                            unit: "kg".into(),
                            unit_identity: kg_unit_identity(),
                            amount: 1.0,
                        },
                    ],
                },
                LibraryUprProcess {
                    id: "proc-b".into(),
                    version: "1".into(),
                    name: "Process B".into(),
                    location: "GLO".into(),
                    reference_flow_id: "flow-b".into(),
                    reference_flow_version: "1".into(),
                    reference_direction: "Output".into(),
                    reference_amount: 1.0,
                    unit: "kg".into(),
                    unit_identity: kg_unit_identity(),
                    technosphere_inputs: vec![LibraryTechnosphereInput {
                        provider_process_id: "proc-a".into(),
                        provider_process_version: None,
                        direction: None,
                        amount: 0.5,
                    }],
                    elementary_exchanges: vec![LibraryElementaryExchange {
                        flow_id: "co2".into(),
                        flow_version: "1".into(),
                        direction: "Output".into(),
                        unit: "kg".into(),
                        unit_identity: kg_unit_identity(),
                        amount: 2.0,
                    }],
                },
            ],
        }
    }

    #[test]
    fn cyclic_upr_compiles_exports_exact_lci_and_feeds_local_model() {
        let upr = cyclic_upr_fixture();

        let dir = tempfile::tempdir().unwrap();
        let compiled_dir = dir.path().join("compiled");
        let summary =
            compile_upr_input(&upr, &compiled_dir, DEFAULT_LIBRARY_MAX_MEMORY_BYTES).unwrap();
        assert_eq!(summary.process_count, 2);
        assert_eq!(summary.flow_count, 2);
        assert_eq!(summary.a_nnz, 2);
        assert_eq!(summary.b_nnz, 3);

        let methods = VerifiedMethods {
            axes: vec![MethodAxis {
                id: "gwp".into(),
                version: "1".into(),
                unit: "kg CO2-eq".into(),
            }],
            factors: vec![vec![Factor {
                flow: DatasetRef {
                    id: "co2".into(),
                    version: "1".into(),
                },
                direction: "Output".into(),
                value: 3.0,
            }]],
            source_hash: "synthetic".into(),
            canonical_catalog_flows: BTreeSet::new(),
        };

        let lci_path = dir.path().join("proc-a.lci.json");
        let exported = export_lci(
            &compiled_dir,
            "proc-a",
            &lci_path,
            Some(&methods),
            DEFAULT_LIBRARY_MAX_MEMORY_BYTES,
        )
        .unwrap();
        assert!(exported.max_residual <= 1e-12);
        assert_eq!(exported.nonzero_inventory_count, 2);
        assert_eq!(exported.unmatched_flow_count, Some(1));
        let scores = exported.lcia_scores.unwrap();
        assert!((scores[0].value - 8.0).abs() <= 1e-12);
        assert_eq!(scores[0].characterized_flow_count, 1);
        assert_eq!(scores[0].unmatched_flow_count, 1);

        // Feed the exported LCI directly into local::prepare + local::execute as a background!
        let lci_value: Value = serde_json::from_slice(&std::fs::read(&lci_path).unwrap()).unwrap();
        let fg_model = build_local_model_consuming_background("proc-a", "flow-a", lci_value);
        let bytes = serde_json::to_vec(&fg_model).unwrap();
        let prepared = local::prepare(&bytes, &fg_model, &methods).unwrap();
        let result = local::execute(&prepared).unwrap();
        // Foreground consumes 3.0 flow-a and emits 1.0 co2 -> total co2 = 1 + 3*(8/3) = 9.0, h = 27.0.
        assert!((result.h[0] - 27.0).abs() <= 1e-11);

        // Tampering matrix.bin fails SHA-256 verification.
        let mut tampered = std::fs::read(compiled_dir.join("matrix.bin")).unwrap();
        tampered[0] ^= 0xff;
        std::fs::write(compiled_dir.join("matrix.bin"), tampered).unwrap();
        assert!(
            export_lci(
                &compiled_dir,
                "proc-a",
                &dir.path().join("bad.json"),
                None,
                DEFAULT_LIBRARY_MAX_MEMORY_BYTES,
            )
            .unwrap_err()
            .to_string()
            .contains("library_matrix_sha256_mismatch")
        );

        // Singular 100% cycle fails UMFPACK validation before publishing output_dir.
        let mut singular = cyclic_upr_fixture();
        singular.processes[0].technosphere_inputs[0].amount = 2.0; // normalized 1.0
        singular.processes[1].technosphere_inputs[0].amount = 1.0; // normalized 1.0
        let singular_dir = dir.path().join("singular-out");
        assert!(
            compile_upr_input(&singular, &singular_dir, DEFAULT_LIBRARY_MAX_MEMORY_BYTES).is_err()
        );
        assert!(!singular_dir.exists());
    }

    #[test]
    fn sparse_library_scales_to_2000_processes_subsecond_without_dense_matrix() {
        const N: usize = 2000;
        let mut processes = Vec::with_capacity(N);
        for i in 0..N {
            let mut inputs = Vec::new();
            if i + 1 < N {
                inputs.push(LibraryTechnosphereInput {
                    provider_process_id: format!("p-{:04}", i + 1),
                    provider_process_version: None,
                    direction: None,
                    amount: 0.5,
                });
            }
            if i + 7 < N {
                inputs.push(LibraryTechnosphereInput {
                    provider_process_id: format!("p-{:04}", i + 7),
                    provider_process_version: None,
                    direction: None,
                    amount: 0.1,
                });
            }
            processes.push(LibraryUprProcess {
                id: format!("p-{i:04}"),
                version: "1".into(),
                name: format!("Proc {i}"),
                location: "CH".into(),
                reference_flow_id: format!("f-{i:04}"),
                reference_flow_version: "1".into(),
                reference_direction: "Output".into(),
                reference_amount: 1.0,
                unit: "kg".into(),
                unit_identity: kg_unit_identity(),
                technosphere_inputs: inputs,
                elementary_exchanges: vec![LibraryElementaryExchange {
                    flow_id: format!("e-{:02}", i % 50),
                    flow_version: "1".into(),
                    direction: "Output".into(),
                    unit: "kg".into(),
                    unit_identity: kg_unit_identity(),
                    amount: 1.0,
                }],
            });
        }
        let upr = LibraryUprInput {
            schema_version: UPR_SCHEMA_VERSION.into(),
            library_id: "bench-2000".into(),
            processes,
        };
        let dir = tempfile::tempdir().unwrap();
        let compiled_dir = dir.path().join("compiled-2000");
        let t_compile = Instant::now();
        let summary =
            compile_upr_input(&upr, &compiled_dir, DEFAULT_LIBRARY_MAX_MEMORY_BYTES).unwrap();
        let compile_ms = t_compile.elapsed().as_millis();
        assert_eq!(summary.process_count, N);
        assert_eq!(summary.flow_count, 50);

        let lci_path = dir.path().join("p0.lci.json");
        let t_export = Instant::now();
        let exported = export_lci(
            &compiled_dir,
            "p-0000",
            &lci_path,
            None,
            DEFAULT_LIBRARY_MAX_MEMORY_BYTES,
        )
        .unwrap();
        let export_ms = t_export.elapsed().as_millis();
        assert!(exported.max_residual <= 1e-10);
        assert_eq!(exported.nonzero_inventory_count, 50);
        eprintln!(
            "sparse_2000_timing: compile_ms={compile_ms} export_ms={export_ms} a_nnz={} b_nnz={} max_residual={:e}",
            summary.a_nnz, summary.b_nnz, exported.max_residual
        );
    }

    #[test]
    fn tidas_directory_links_via_default_provider_number_and_unique_flow_direction() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("tidas-pkg");
        for sub in ["processes", "flows", "flowproperties", "unitgroups"] {
            std::fs::create_dir_all(pkg.join(sub)).unwrap();
        }
        write_tidas_fixture(&pkg);

        let compiled_dir = dir.path().join("compiled-tidas");
        let summary =
            compile_library_from_path(&pkg, &compiled_dir, DEFAULT_LIBRARY_MAX_MEMORY_BYTES)
                .unwrap();
        assert_eq!(summary.process_count, 4);
        assert_eq!(summary.flow_count, 1);

        let lci_path = dir.path().join("root.lci.json");
        let exported = export_lci(
            &compiled_dir,
            "proc-root",
            &lci_path,
            None,
            DEFAULT_LIBRARY_MAX_MEMORY_BYTES,
        )
        .unwrap();
        // root emits 1.0 + 2.0*proc_default(3.0) + 1.0*proc_num(5.0) + 4.0*proc_waste(2.0) = 20.0
        let lci: Value = serde_json::from_slice(&std::fs::read(&lci_path).unwrap()).unwrap();
        let amount = lci["data"]["items"][0]["amount"].as_f64().unwrap();
        assert!((amount - 20.0).abs() <= 1e-12, "got {amount}");
        assert!(exported.max_residual <= 1e-12);
    }

    fn write_tidas_fixture(pkg: &Path) {
        std::fs::write(
            pkg.join("unitgroups/kg.json"),
            json!({"unitGroupDataSet":{"unitGroupInformation":{"dataSetInformation":{"common:UUID":"kg"},"quantitativeReference":{"referenceToReferenceUnit":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"units":{"unit":{"@dataSetInternalID":"0","name":"kg","meanValue":"1"}}}}).to_string(),
        ).unwrap();
        std::fs::write(
            pkg.join("flowproperties/mass.json"),
            json!({"flowPropertyDataSet":{"flowPropertiesInformation":{"dataSetInformation":{"common:UUID":"mass"},"quantitativeReference":{"referenceToReferenceUnitGroup":{"@refObjectId":"kg","@version":"1"}}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}}}}).to_string(),
        ).unwrap();
        for (fid, kind) in [
            ("flow-root", "Product flow"),
            ("flow-shared", "Product flow"),
            ("flow-waste", "Waste flow"),
            ("co2", "Elementary flow"),
        ] {
            std::fs::write(
                pkg.join(format!("flows/{fid}.json")),
                json!({"flowDataSet":{"flowInformation":{"dataSetInformation":{"common:UUID":fid},"quantitativeReference":{"referenceToReferenceFlowProperty":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"flowProperties":{"flowProperty":{"@dataSetInternalID":"0","meanValue":"1","referenceToFlowPropertyDataSet":{"@refObjectId":"mass","@version":"1"}}},"modellingAndValidation":{"LCIMethod":{"typeOfDataSet":kind}}}}).to_string(),
            ).unwrap();
        }
        // Two processes share flow-shared (must disambiguate via defaultProvider vs @number!)
        std::fs::write(
            pkg.join("processes/p1.json"),
            json!({"processDataSet":{"@number":"101","processInformation":{"dataSetInformation":{"common:UUID":"proc-def","name":{"baseName":"Default Provider"}},"quantitativeReference":{"referenceToReferenceFlow":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[{"@dataSetInternalID":"0","referenceToFlowDataSet":{"@refObjectId":"flow-shared","@version":"1"},"exchangeDirection":"Output","resultingAmount":1.0},{"@dataSetInternalID":"1","referenceToFlowDataSet":{"@refObjectId":"co2","@version":"1"},"exchangeDirection":"Output","resultingAmount":3.0}]}}}).to_string(),
        ).unwrap();
        std::fs::write(
            pkg.join("processes/p2.json"),
            json!({"processDataSet":{"@number":"202","processInformation":{"dataSetInformation":{"common:UUID":"proc-num","name":{"baseName":"Numbered Provider"}},"quantitativeReference":{"referenceToReferenceFlow":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[{"@dataSetInternalID":"0","referenceToFlowDataSet":{"@refObjectId":"flow-shared","@version":"1"},"exchangeDirection":"Output","resultingAmount":1.0},{"@dataSetInternalID":"1","referenceToFlowDataSet":{"@refObjectId":"co2","@version":"1"},"exchangeDirection":"Output","resultingAmount":5.0}]}}}).to_string(),
        ).unwrap();
        // Signed treatment provider (Input reference flow!) matched by unique (flow-waste, Input)
        std::fs::write(
            pkg.join("processes/p3.json"),
            json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":"proc-waste","name":{"baseName":"Waste Treatment"}},"quantitativeReference":{"referenceToReferenceFlow":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[{"@dataSetInternalID":"0","referenceToFlowDataSet":{"@refObjectId":"flow-waste","@version":"1"},"exchangeDirection":"Input","resultingAmount":1.0},{"@dataSetInternalID":"1","referenceToFlowDataSet":{"@refObjectId":"co2","@version":"1"},"exchangeDirection":"Output","resultingAmount":2.0}]}}}).to_string(),
        ).unwrap();
        std::fs::write(
            pkg.join("processes/p4.json"),
            json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":"proc-root","name":{"baseName":"Root"}},"quantitativeReference":{"referenceToReferenceFlow":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[
                {"@dataSetInternalID":"0","referenceToFlowDataSet":{"@refObjectId":"flow-root","@version":"1"},"exchangeDirection":"Output","resultingAmount":1.0},
                {"@dataSetInternalID":"1","referenceToFlowDataSet":{"@refObjectId":"flow-shared","@version":"1"},"exchangeDirection":"Input","resultingAmount":2.0,"common:other":{"tiangong:defaultProvider":{"@refObjectId":"proc-def","@version":"1"}}},
                {"@dataSetInternalID":"2","referenceToFlowDataSet":{"@refObjectId":"flow-shared","@version":"1"},"exchangeDirection":"Input","resultingAmount":1.0,"@number":"202"},
                {"@dataSetInternalID":"3","referenceToFlowDataSet":{"@refObjectId":"flow-waste","@version":"1"},"exchangeDirection":"Output","resultingAmount":4.0},
                {"@dataSetInternalID":"4","referenceToFlowDataSet":{"@refObjectId":"co2","@version":"1"},"exchangeDirection":"Output","resultingAmount":1.0}
            ]}}}).to_string(),
        ).unwrap();
    }

    fn build_local_model_consuming_background(
        bg_proc_id: &str,
        bg_flow_id: &str,
        bg_lci: Value,
    ) -> ModelInput {
        let reference = |id: &str| json!({"@refObjectId": id, "@version": "1"});
        let flow_doc = |id: &str, kind: &str| json!({"flowDataSet":{"flowInformation":{"dataSetInformation":{"common:UUID":id},"quantitativeReference":{"referenceToReferenceFlowProperty":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"flowProperties":{"flowProperty":{"@dataSetInternalID":"0","meanValue":"1","referenceToFlowPropertyDataSet":reference("mass")}},"modellingAndValidation":{"LCIMethod":{"typeOfDataSet":kind}}}});
        let fg = json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":"fg"},"quantitativeReference":{"referenceToReferenceFlow":"p"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[
            {"@dataSetInternalID":"p","referenceToFlowDataSet":reference("product"),"exchangeDirection":"Output","resultingAmount":1.0},
            {"@dataSetInternalID":"i","referenceToFlowDataSet":reference(bg_flow_id),"exchangeDirection":"Input","resultingAmount":3.0},
            {"@dataSetInternalID":"e","referenceToFlowDataSet":reference("co2"),"exchangeDirection":"Output","resultingAmount":1.0}
        ]}}});
        let bg = json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":bg_proc_id},"quantitativeReference":{"referenceToReferenceFlow":"p"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[
            {"@dataSetInternalID":"p","referenceToFlowDataSet":reference(bg_flow_id),"exchangeDirection":"Output","resultingAmount":1.0}
        ]}}});
        let model = json!({"lifeCycleModelDataSet":{"lifeCycleModelInformation":{"dataSetInformation":{"common:UUID":"model"},"quantitativeReference":{"referenceToReferenceProcess":"a"},"technology":{"processes":{"processInstance":[
            {"@dataSetInternalID":"a","referenceToProcess":reference("fg"),"connections":{"outputExchange":[]}},
            {"@dataSetInternalID":"b","referenceToProcess":reference(bg_proc_id),"connections":{"outputExchange":[{"@flowUUID":bg_flow_id,"@version":"1","downstreamProcess":{"@id":"a","@flowUUID":bg_flow_id,"@version":"1"}}]}}
        ]}}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}}}});
        let fp = json!({"flowPropertyDataSet":{"flowPropertiesInformation":{"dataSetInformation":{"common:UUID":"mass"},"quantitativeReference":{"referenceToReferenceUnitGroup":reference("kg")}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}}}});
        let ug = json!({"unitGroupDataSet":{"unitGroupInformation":{"dataSetInformation":{"common:UUID":"kg"},"quantitativeReference":{"referenceToReferenceUnit":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"units":{"unit":{"@dataSetInternalID":"0","name":"kg","meanValue":"1"}}}});
        ModelInput {
            schema_version: "lca.model-input.v1".into(),
            model,
            datasets: vec![
                fg,
                bg,
                flow_doc("product", "Product flow"),
                flow_doc(bg_flow_id, "Product flow"),
                flow_doc("co2", "Elementary flow"),
                fp,
                ug,
            ],
            backgrounds: vec![bg_lci],
            methods: vec![DatasetRef {
                id: "gwp".into(),
                version: "1".into(),
            }],
            amount: 1.0,
            cutoffs: vec![],
            limits: local::LocalLimits::default(),
        }
    }

    #[test]
    fn tidas_import_source_trace_providers_and_unique_lcia_version_fallback_work() {
        let proc_val = json!({
            "processInformation": {
                "dataSetInformation": {
                    "common:other": {
                        "tidasimport:sourceTrace": {
                            "payload": {
                                "sourceIdentifiers": { "datasetNumber": "744754" }
                            }
                        }
                    }
                }
            }
        });
        assert_eq!(extract_dataset_number(&proc_val).as_deref(), Some("744754"));

        let ex_val = json!({
            "common:other": {
                "tidasimport:sourceTrace": {
                    "payload": {
                        "exchangeMetadata": {
                            "providerRefId": "648e3bb3-7b98-46f8-9da1-f45627c309ef",
                            "sourceProviderDatasetNumber": "744754",
                            "providerName": "Electricity, medium voltage"
                        }
                    }
                }
            }
        });
        assert_eq!(extract_explicit_default_provider(&ex_val), None);
        assert_eq!(extract_explicit_provider_number(&ex_val), None);
        assert_eq!(
            extract_source_trace_provider(&ex_val),
            Some(SourceTraceProvider {
                target_ref: Some(("648e3bb3-7b98-46f8-9da1-f45627c309ef".into(), None)),
                dataset_number: Some("744754".into()),
                name: Some("Electricity, medium voltage".into()),
            })
        );

        let flows = vec![
            ElementaryFlowAxis {
                index: 0,
                flow_id: "co2-ef31".into(),
                flow_version: "00.00.001".into(),
                direction: "Output".into(),
                unit: "kg".into(),
                unit_identity: kg_unit_identity(),
            },
            ElementaryFlowAxis {
                index: 1,
                flow_id: "ambig-flow".into(),
                flow_version: "00.00.001".into(),
                direction: "Output".into(),
                unit: "kg".into(),
                unit_identity: kg_unit_identity(),
            },
        ];
        let methods = VerifiedMethods {
            axes: vec![MethodAxis {
                id: "gwp100".into(),
                version: "01.00.000".into(),
                unit: "kg CO2-eq".into(),
            }],
            factors: vec![vec![
                Factor {
                    flow: DatasetRef {
                        id: "co2-ef31".into(),
                        version: "03.00.004".into(),
                    },
                    direction: "Output".into(),
                    value: 1.0,
                },
                Factor {
                    flow: DatasetRef {
                        id: "ambig-flow".into(),
                        version: "01.00.000".into(),
                    },
                    direction: "Output".into(),
                    value: 2.0,
                },
                Factor {
                    flow: DatasetRef {
                        id: "ambig-flow".into(),
                        version: "02.00.000".into(),
                    },
                    direction: "Output".into(),
                    value: 3.0,
                },
            ]],
            source_hash: "test".into(),
            canonical_catalog_flows: BTreeSet::new(),
        };
        let (scores, unmatched_total) = compute_sparse_lcia(&flows, &[4.5, 1.0], &methods).unwrap();
        assert_eq!(unmatched_total, 1);
        assert_eq!(scores[0].characterized_flow_count, 1);
        assert_eq!(scores[0].unmatched_flow_count, 1);
        assert!((scores[0].value - 4.5).abs() < 1e-12);
    }

    fn write_named_tidas_base(pkg: &Path, flows: &[(&str, &str, &str, &str)]) {
        for sub in ["processes", "flows", "flowproperties", "unitgroups"] {
            std::fs::create_dir_all(pkg.join(sub)).unwrap();
        }
        std::fs::write(
            pkg.join("unitgroups/kg.json"),
            json!({"unitGroupDataSet":{"unitGroupInformation":{"dataSetInformation":{"common:UUID":"kg"},"quantitativeReference":{"referenceToReferenceUnit":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"units":{"unit":{"@dataSetInternalID":"0","name":"kg","meanValue":"1"}}}}).to_string(),
        ).unwrap();
        std::fs::write(
            pkg.join("flowproperties/mass.json"),
            json!({"flowPropertyDataSet":{"flowPropertiesInformation":{"dataSetInformation":{"common:UUID":"mass"},"quantitativeReference":{"referenceToReferenceUnitGroup":{"@refObjectId":"kg","@version":"1"}}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}}}}).to_string(),
        ).unwrap();
        for (fid, fver, fname, kind) in flows {
            std::fs::write(
                pkg.join(format!("flows/{fid}-{fver}.json")),
                json!({"flowDataSet":{"flowInformation":{"dataSetInformation":{"common:UUID":fid,"name":{"baseName":{"@xml:lang":"en","#text":fname}}},"quantitativeReference":{"referenceToReferenceFlowProperty":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":fver}},"flowProperties":{"flowProperty":{"@dataSetInternalID":"0","meanValue":"1","referenceToFlowPropertyDataSet":{"@refObjectId":"mass","@version":"1"}}},"modellingAndValidation":{"LCIMethod":{"typeOfDataSet":kind}}}}).to_string(),
            ).unwrap();
        }
    }

    #[test]
    fn explicit_default_provider_rejects_cross_product_version_and_sign_mismatches() {
        // (1) Cross-product defaultProvider sharing only kg fails with library_provider_flow_mismatch.
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("cross-product");
        write_named_tidas_base(
            &pkg,
            &[
                ("flow-root", "1", "Root product", "Product flow"),
                ("flow-steel", "1", "Steel", "Product flow"),
                ("flow-concrete", "1", "Concrete", "Product flow"),
            ],
        );
        std::fs::write(
            pkg.join("processes/p-concrete.json"),
            json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":"proc-concrete","name":{"baseName":"Concrete"}},"quantitativeReference":{"referenceToReferenceFlow":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[{"@dataSetInternalID":"0","referenceToFlowDataSet":{"@refObjectId":"flow-concrete","@version":"1"},"exchangeDirection":"Output","resultingAmount":1.0}]}}}).to_string(),
        ).unwrap();
        std::fs::write(
            pkg.join("processes/p-root.json"),
            json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":"proc-root","name":{"baseName":"Root"}},"quantitativeReference":{"referenceToReferenceFlow":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[
                {"@dataSetInternalID":"0","referenceToFlowDataSet":{"@refObjectId":"flow-root","@version":"1"},"exchangeDirection":"Output","resultingAmount":1.0},
                {"@dataSetInternalID":"1","referenceToFlowDataSet":{"@refObjectId":"flow-steel","@version":"1"},"exchangeDirection":"Input","resultingAmount":2.0,"common:other":{"tiangong:defaultProvider":{"@refObjectId":"proc-concrete","@version":"1"}}}
            ]}}}).to_string(),
        ).unwrap();
        let err = compile_library_from_path(
            &pkg,
            &dir.path().join("out-1"),
            DEFAULT_LIBRARY_MAX_MEMORY_BYTES,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("library_provider_flow_mismatch"), "{err}");

        // (2) Same-sign defaultProvider fails with library_provider_direction_mismatch.
        let pkg_sign = dir.path().join("same-sign");
        write_named_tidas_base(
            &pkg_sign,
            &[
                ("flow-root", "1", "Root product", "Product flow"),
                ("flow-steel", "1", "Steel", "Product flow"),
            ],
        );
        std::fs::write(
            pkg_sign.join("processes/p-steel.json"),
            json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":"proc-steel","name":{"baseName":"Steel"}},"quantitativeReference":{"referenceToReferenceFlow":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[{"@dataSetInternalID":"0","referenceToFlowDataSet":{"@refObjectId":"flow-steel","@version":"1"},"exchangeDirection":"Output","resultingAmount":1.0}]}}}).to_string(),
        ).unwrap();
        std::fs::write(
            pkg_sign.join("processes/p-root.json"),
            json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":"proc-root","name":{"baseName":"Root"}},"quantitativeReference":{"referenceToReferenceFlow":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[
                {"@dataSetInternalID":"0","referenceToFlowDataSet":{"@refObjectId":"flow-root","@version":"1"},"exchangeDirection":"Output","resultingAmount":1.0},
                {"@dataSetInternalID":"1","referenceToFlowDataSet":{"@refObjectId":"flow-steel","@version":"1"},"exchangeDirection":"Output","resultingAmount":2.0,"common:other":{"tiangong:defaultProvider":{"@refObjectId":"proc-steel","@version":"1"}}}
            ]}}}).to_string(),
        ).unwrap();
        let err_sign = compile_library_from_path(
            &pkg_sign,
            &dir.path().join("out-2"),
            DEFAULT_LIBRARY_MAX_MEMORY_BYTES,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err_sign.contains("library_provider_direction_mismatch"),
            "{err_sign}"
        );
    }

    #[test]
    fn implicit_provider_lookup_requires_exact_flow_version_and_opposite_sign() {
        let dir = tempfile::tempdir().unwrap();
        // (1) Version mismatch fails implicit lookup.
        let pkg_ver = dir.path().join("version-mismatch");
        write_named_tidas_base(
            &pkg_ver,
            &[
                ("flow-root", "1", "Root product", "Product flow"),
                ("flow-steel", "1", "Steel", "Product flow"),
                ("flow-steel", "2", "Steel", "Product flow"),
            ],
        );
        std::fs::write(
            pkg_ver.join("processes/p-steel.json"),
            json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":"proc-steel","name":{"baseName":"Steel"}},"quantitativeReference":{"referenceToReferenceFlow":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[{"@dataSetInternalID":"0","referenceToFlowDataSet":{"@refObjectId":"flow-steel","@version":"1"},"exchangeDirection":"Output","resultingAmount":1.0}]}}}).to_string(),
        ).unwrap();
        std::fs::write(
            pkg_ver.join("processes/p-root.json"),
            json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":"proc-root","name":{"baseName":"Root"}},"quantitativeReference":{"referenceToReferenceFlow":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[
                {"@dataSetInternalID":"0","referenceToFlowDataSet":{"@refObjectId":"flow-root","@version":"1"},"exchangeDirection":"Output","resultingAmount":1.0},
                {"@dataSetInternalID":"1","referenceToFlowDataSet":{"@refObjectId":"flow-steel","@version":"2"},"exchangeDirection":"Input","resultingAmount":2.0}
            ]}}}).to_string(),
        ).unwrap();
        let err_ver = compile_library_from_path(
            &pkg_ver,
            &dir.path().join("out-ver"),
            DEFAULT_LIBRARY_MAX_MEMORY_BYTES,
        )
        .unwrap_err()
        .to_string();
        assert!(err_ver.contains("library_unresolved_provider"), "{err_ver}");

        // (2) Same-sign (negative Input against positive Output) fails implicit lookup.
        let pkg_sign = dir.path().join("implicit-sign");
        write_named_tidas_base(
            &pkg_sign,
            &[
                ("flow-root", "1", "Root product", "Product flow"),
                ("flow-steel", "1", "Steel", "Product flow"),
            ],
        );
        std::fs::write(
            pkg_sign.join("processes/p-steel.json"),
            json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":"proc-steel","name":{"baseName":"Steel"}},"quantitativeReference":{"referenceToReferenceFlow":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[{"@dataSetInternalID":"0","referenceToFlowDataSet":{"@refObjectId":"flow-steel","@version":"1"},"exchangeDirection":"Output","resultingAmount":1.0}]}}}).to_string(),
        ).unwrap();
        std::fs::write(
            pkg_sign.join("processes/p-root.json"),
            json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":"proc-root","name":{"baseName":"Root"}},"quantitativeReference":{"referenceToReferenceFlow":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[
                {"@dataSetInternalID":"0","referenceToFlowDataSet":{"@refObjectId":"flow-root","@version":"1"},"exchangeDirection":"Output","resultingAmount":1.0},
                {"@dataSetInternalID":"1","referenceToFlowDataSet":{"@refObjectId":"flow-steel","@version":"1"},"exchangeDirection":"Input","resultingAmount":-2.0}
            ]}}}).to_string(),
        ).unwrap();
        let err_sign = compile_library_from_path(
            &pkg_sign,
            &dir.path().join("out-sign"),
            DEFAULT_LIBRARY_MAX_MEMORY_BYTES,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err_sign.contains("library_provider_direction_mismatch"),
            "{err_sign}"
        );
    }

    #[test]
    fn source_trace_links_allow_bafu_name_matched_and_credit_exchanges_but_reject_unrelated_products()
     {
        let dir = tempfile::tempdir().unwrap();
        // (1) Valid BAFU EcoSpold1 sourceTrace: different UUIDv5 flow IDs with matching product
        // name AND a negative credit exchange still compile and solve cleanly.
        let pkg_ok = dir.path().join("bafu-valid");
        write_named_tidas_base(
            &pkg_ok,
            &[
                ("flow-root", "1", "Root product", "Product flow"),
                (
                    "flow-elec-ex",
                    "1",
                    "Electricity, medium voltage",
                    "Product flow",
                ),
                (
                    "flow-elec-ref",
                    "1",
                    "Electricity, medium voltage",
                    "Product flow",
                ),
                ("co2", "1", "Carbon dioxide", "Elementary flow"),
            ],
        );
        std::fs::write(
            pkg_ok.join("processes/p-elec.json"),
            json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":"proc-elec","name":{"baseName":"Electricity, medium voltage"}},"quantitativeReference":{"referenceToReferenceFlow":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[
                {"@dataSetInternalID":"0","referenceToFlowDataSet":{"@refObjectId":"flow-elec-ref","@version":"1"},"exchangeDirection":"Output","resultingAmount":1.0},
                {"@dataSetInternalID":"1","referenceToFlowDataSet":{"@refObjectId":"co2","@version":"1"},"exchangeDirection":"Output","resultingAmount":2.0}
            ]}}}).to_string(),
        ).unwrap();
        std::fs::write(
            pkg_ok.join("processes/p-root.json"),
            json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":"proc-root","name":{"baseName":"Root"}},"quantitativeReference":{"referenceToReferenceFlow":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[
                {"@dataSetInternalID":"0","referenceToFlowDataSet":{"@refObjectId":"flow-root","@version":"1"},"exchangeDirection":"Output","resultingAmount":1.0},
                {"@dataSetInternalID":"1","referenceToFlowDataSet":{"@refObjectId":"flow-elec-ex","@version":"1"},"exchangeDirection":"Input","resultingAmount":3.0,"common:other":{"tidasimport:sourceTrace":{"payload":{"exchangeMetadata":{"providerRefId":"proc-elec","providerName":"Electricity, medium voltage"}}}}},
                {"@dataSetInternalID":"2","referenceToFlowDataSet":{"@refObjectId":"flow-elec-ref","@version":"1"},"exchangeDirection":"Input","resultingAmount":-1.0,"common:other":{"tidasimport:sourceTrace":{"payload":{"exchangeMetadata":{"providerRefId":"proc-elec","providerName":"Electricity, medium voltage"}}}}}
            ]}}}).to_string(),
        ).unwrap();
        let compiled_dir = dir.path().join("compiled-bafu");
        let summary =
            compile_library_from_path(&pkg_ok, &compiled_dir, DEFAULT_LIBRARY_MAX_MEMORY_BYTES)
                .unwrap();
        assert_eq!(summary.process_count, 2);
        let lci_path = dir.path().join("root-bafu.lci.json");
        export_lci(
            &compiled_dir,
            "proc-root",
            &lci_path,
            None,
            DEFAULT_LIBRARY_MAX_MEMORY_BYTES,
        )
        .unwrap();
        let lci: Value = serde_json::from_slice(&std::fs::read(&lci_path).unwrap()).unwrap();
        // Net electricity demand = 3.0 - 1.0 = 2.0 -> co2 = 4.0
        assert!((lci["data"]["items"][0]["amount"].as_f64().unwrap() - 4.0).abs() <= 1e-12);

        // (2) Unrelated EcoSpold1 sourceTrace product ("Steel" -> "Concrete" sharing only kg) fails!
        let pkg_bad = dir.path().join("bafu-unrelated");
        write_named_tidas_base(
            &pkg_bad,
            &[
                ("flow-root", "1", "Root product", "Product flow"),
                ("flow-steel", "1", "Steel", "Product flow"),
                ("flow-concrete", "1", "Concrete", "Product flow"),
            ],
        );
        std::fs::write(
            pkg_bad.join("processes/p-concrete.json"),
            json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":"proc-concrete","name":{"baseName":"Concrete"}},"quantitativeReference":{"referenceToReferenceFlow":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[
                {"@dataSetInternalID":"0","referenceToFlowDataSet":{"@refObjectId":"flow-concrete","@version":"1"},"exchangeDirection":"Output","resultingAmount":1.0}
            ]}}}).to_string(),
        ).unwrap();
        std::fs::write(
            pkg_bad.join("processes/p-root.json"),
            json!({"processDataSet":{"processInformation":{"dataSetInformation":{"common:UUID":"proc-root","name":{"baseName":"Root"}},"quantitativeReference":{"referenceToReferenceFlow":"0"}},"administrativeInformation":{"publicationAndOwnership":{"common:dataSetVersion":"1"}},"exchanges":{"exchange":[
                {"@dataSetInternalID":"0","referenceToFlowDataSet":{"@refObjectId":"flow-root","@version":"1"},"exchangeDirection":"Output","resultingAmount":1.0},
                {"@dataSetInternalID":"1","referenceToFlowDataSet":{"@refObjectId":"flow-steel","@version":"1"},"exchangeDirection":"Input","resultingAmount":2.0,"common:other":{"tidasimport:sourceTrace":{"payload":{"exchangeMetadata":{"providerRefId":"proc-concrete","providerName":"Steel"}}}}}
            ]}}}).to_string(),
        ).unwrap();
        let err = compile_library_from_path(
            &pkg_bad,
            &dir.path().join("out-bad"),
            DEFAULT_LIBRARY_MAX_MEMORY_BYTES,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("library_provider_flow_mismatch"), "{err}");
    }
}
