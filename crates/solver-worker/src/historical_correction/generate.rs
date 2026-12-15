use super::method_source::{BoundMethodSet, OriginalBundleBinding};
use super::plan::SnapshotPlan;
use super::projection::{self, Direction, Exchange, Factor, FlowKey, Location, Method};
use super::{Context, canonical, private_directory, read_bound, write_new};
use crate::{
    artifacts,
    calculation_bundle::{CalculationBundleArtifactRef, CalculationBundleWriter},
    compiled_graph::{
        CompiledExchangeDirection, CompiledReleaseEvidence, CompiledReleaseSourceDataset,
        CompiledReleaseSourceDatasetType,
    },
    snapshot_artifacts::{self, DecodedSnapshotReleaseEvidence, SnapshotLinkedArtifact},
    snapshot_index::SnapshotIndexDocument,
};
use anyhow::{Context as _, Result, ensure};
use serde_json::{Value, json};
use solver_core::{ModelSparseData, NumericOptions, SolveOptions, SparseTriplet};
use std::{collections::BTreeSet, fs, io::Read, path::Path};
use uuid::Uuid;

fn file(
    context: &Context<'_>,
    root: &Path,
    path: &str,
    role: &str,
    bytes: &[u8],
    files: &mut Vec<Value>,
) -> Result<Value> {
    let relative = super::safe_relative(path)?;
    let destination = root.join(relative);
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    write_new(&destination, bytes)?;
    let key = if path.starts_with("calculation-bundles/") {
        path.to_owned()
    } else {
        format!(
            "snapshots/{}/{path}",
            root.file_name()
                .context("historical_output_name")?
                .to_string_lossy()
        )
    };
    let row = json!({"role":role,"path":path,"sha256":crate::calculation_evidence::sha256_bytes(bytes),"bytes":bytes.len(),"object_key":key,"url":format!("{}{key}",context.base)});
    files.push(row.clone());
    Ok(row)
}
fn linked(row: &Value, format: &str, content_type: &str) -> Result<SnapshotLinkedArtifact> {
    Ok(SnapshotLinkedArtifact {
        format: format.into(),
        object_url: row["url"].as_str().context("historical_url")?.into(),
        sha256: row["sha256"].as_str().context("historical_sha")?.into(),
        byte_size: row["bytes"].as_u64().context("historical_size")?,
        content_type: content_type.into(),
    })
}
fn source_datasets(bytes: &[u8]) -> Result<Vec<CompiledReleaseSourceDataset>> {
    let decoder = zstd::stream::read::Decoder::new(bytes)?;
    let mut uncompressed = Vec::new();
    decoder
        .take(512 * 1024 * 1024 + 1)
        .read_to_end(&mut uncompressed)?;
    ensure!(
        uncompressed.len() <= 512 * 1024 * 1024,
        "historical_source_decoded_limit"
    );
    let body: Value = serde_json::from_slice(&uncompressed)?;
    ensure!(
        body["version"] == 1 && body["format"] == "snapshot-source-closure-json-zstd:v1",
        "historical_source_format"
    );
    Ok(serde_json::from_value(body["sourceDatasets"].clone())?)
}
fn direction(d: CompiledExchangeDirection) -> Direction {
    match d {
        CompiledExchangeDirection::Input => Direction::Input,
        CompiledExchangeDirection::Output => Direction::Output,
    }
}
fn numeric(value: &Value) -> Result<f64> {
    let x = if let Some(v) = value.as_f64() {
        v
    } else {
        value.as_str().context("historical_factor_value")?.parse()?
    };
    ensure!(x.is_finite(), "historical_nonfinite_factor");
    Ok(x)
}
fn historical_methods(
    index: &SnapshotIndexDocument,
    evidence: &CompiledReleaseEvidence,
    active_flows: &BTreeSet<FlowKey>,
) -> Result<Vec<Method>> {
    let mut methods = Vec::new();
    for source in &evidence.source_datasets {
        if source.dataset_type != CompiledReleaseSourceDatasetType::LciaMethod {
            continue;
        }
        let canonical_id = source
            .document
            .pointer("/LCIAMethodDataSet/LCIAMethodInformation/dataSetInformation/common:UUID")
            .and_then(Value::as_str)
            .context("historical_method_identity")?;
        let canonical_id = Uuid::parse_str(canonical_id)?;
        let targets = index
            .impact_map
            .iter()
            .filter(|m| {
                (m.impact_id == source.dataset_id || m.impact_id == canonical_id)
                    && m.impact_version.as_deref() == Some(source.dataset_version.as_str())
            })
            .collect::<Vec<_>>();
        if targets.is_empty() {
            continue;
        }
        ensure!(targets.len() == 1, "historical_method_alias_ambiguity");
        let factors = source
            .document
            .pointer("/LCIAMethodDataSet/characterisationFactors/factor")
            .and_then(Value::as_array)
            .context("historical_method_factors")?;
        let mut selected = Vec::new();
        for factor in factors {
            let flow = factor
                .pointer("/referenceToFlowDataSet/@refObjectId")
                .and_then(Value::as_str)
                .context("historical_factor_flow")?;
            let flow = Uuid::parse_str(flow)?;
            let Some(version) = factor
                .pointer("/referenceToFlowDataSet/@version")
                .and_then(Value::as_str)
            else {
                continue;
            };
            let sign = match factor.get("exchangeDirection").and_then(Value::as_str) {
                Some("Input") => Direction::Input,
                Some("Output") => Direction::Output,
                _ => continue,
            };
            let key = FlowKey {
                id: flow.to_string(),
                version: version.into(),
                direction: sign,
            };
            if !active_flows.contains(&key) {
                continue;
            }
            let location = match factor.get("location") {
                None => Location::Absent,
                Some(Value::String(s)) => Location::Text(s.clone()),
                _ => Location::Other,
            };
            let value = numeric(
                factor
                    .get("meanValue")
                    .or_else(|| factor.get("meanAmount"))
                    .or_else(|| factor.get("resultingAmount"))
                    .context("historical_factor_amount")?,
            )?;
            selected.push(Factor {
                flow: key,
                value,
                location,
            });
        }
        methods.push(Method {
            index: usize::try_from(targets[0].impact_index)?,
            factors: selected,
        });
    }
    Ok(methods)
}

fn projected_model(
    original: &ModelSparseData,
    index: &SnapshotIndexDocument,
    evidence: &CompiledReleaseEvidence,
    sid: Uuid,
) -> Result<(ModelSparseData, Value)> {
    let exchanges = evidence
        .biosphere_edges
        .iter()
        .map(|e| Exchange {
            flow: FlowKey {
                id: e.flow_id.to_string(),
                version: e.flow_version.clone(),
                direction: direction(e.direction),
            },
            process_index: usize::try_from(e.process_idx).unwrap_or(usize::MAX),
            normalized_amount: e.normalized_mean_amount,
        })
        .collect::<Vec<_>>();
    let active_flows = exchanges
        .iter()
        .map(|e| e.flow.clone())
        .collect::<BTreeSet<_>>();
    let methods = historical_methods(index, evidence, &active_flows)?;
    let projection = projection::project(
        usize::try_from(original.process_count)?,
        usize::try_from(original.impact_count)?,
        &exchanges,
        &methods,
    )
    .map_err(|_| anyhow::anyhow!("historical_projection_rejected"))?;
    let convert = |entries: Vec<projection::Triplet>| -> Result<Vec<SparseTriplet>> {
        entries
            .into_iter()
            .map(|e| {
                Ok(SparseTriplet {
                    row: i32::try_from(e.row)?,
                    col: i32::try_from(e.col)?,
                    value: e.value,
                })
            })
            .collect()
    };
    let axis = json!(projection.flows.iter().enumerate().map(|(i, f)| json!({"flow_index":i,"flow_id":f.id,"flow_version":f.version,"direction":match f.direction{Direction::Input=>"Input",Direction::Output=>"Output"}})).collect::<Vec<_>>());
    Ok((
        ModelSparseData {
            model_version: sid,
            process_count: original.process_count,
            flow_count: i32::try_from(projection.flows.len())?,
            impact_count: original.impact_count,
            technosphere_entries: original.technosphere_entries.clone(),
            biosphere_entries: convert(projection.biosphere)?,
            characterization_factors: convert(projection.characterization)?,
        },
        axis,
    ))
}

fn validate_packet_scope(spec: &SnapshotPlan, packet: &Value) -> Result<()> {
    let scope = &packet["scope_receipt"];
    ensure!(
        scope["scope"] == "verified_input_scope"
            && scope["protected"] == false
            && scope["snapshot_tag"] == spec.source_snapshot_tag
            && scope["matrix_sha256"] == spec.original_snapshot.sha256
            && scope["index_sha256"] == spec.original_index.sha256
            && scope["source_sha256"] == spec.source_closure.sha256,
        "historical_packet_source_binding"
    );
    Ok(())
}
fn validate_original_single(old: &Value, request: &Value, impact_count: i32) -> Result<()> {
    ensure!(old["version"] == 1, "historical_original_single_version");
    if request["solve"]["return_h"].as_bool().unwrap_or(true) {
        let h = old["payload"]["h"]
            .as_array()
            .context("historical_original_single_h")?;
        ensure!(
            h.len() == usize::try_from(impact_count)?
                && h.iter().all(|v| v.as_f64().is_some_and(f64::is_finite)),
            "historical_original_single_h_shape"
        );
    }
    Ok(())
}
fn validate_original_all_unit(
    old: &Value,
    query: &[u8],
    query_sha256: &str,
    manifest_sha256: &str,
    job: &Value,
) -> Result<()> {
    let query: Value = serde_json::from_slice(query)?;
    ensure!(
        old["version"] == 2
            && old["payload"]["query_index"]["artifactSha256"] == query_sha256
            && old["payload"]["canonical_result"]["manifestSha256"] == manifest_sha256
            && old["payload"]["canonical_result"] == query["calculationBundle"]
            && query["jobId"] == job["job_id"]
            && query["calculationBundle"]["calculationId"] == job["job_id"],
        "historical_original_all_unit_chain"
    );
    Ok(())
}
#[allow(clippy::too_many_lines)]
pub(super) fn snapshot(context: &Context<'_>, spec: &SnapshotPlan) -> Result<Value> {
    let packet: Value = serde_json::from_slice(&read_bound(context.input, &spec.input_packet)?)?;
    let original_bytes = read_bound(context.input, &spec.original_snapshot)?;
    validate_packet_scope(spec, &packet)?;
    let original = super::hdf5_input::snapshot(&original_bytes, context.output)?;
    ensure!(
        original.snapshot_id != spec.snapshot_id,
        "historical_new_snapshot_required"
    );
    let mut index: SnapshotIndexDocument =
        serde_json::from_slice(&read_bound(context.input, &spec.original_index)?)?;
    ensure!(
        index.process_map.len() == usize::try_from(index.process_count)?
            && index.impact_map.len() == usize::try_from(index.impact_count)?
            && index.snapshot_id == original.snapshot_id
            && index.process_count == original.payload.process_count
            && index.impact_count == original.payload.impact_count,
        "historical_original_axes"
    );
    ensure!(
        index.process_count > 0
            && index.process_count <= 1024
            && index.impact_count > 0
            && index.impact_count <= 128,
        "historical_operator_bounds"
    );
    let process_positions = index
        .process_map
        .iter()
        .map(|p| p.process_index)
        .collect::<BTreeSet<_>>();
    let impact_positions = index
        .impact_map
        .iter()
        .map(|p| p.impact_index)
        .collect::<BTreeSet<_>>();
    ensure!(
        process_positions == (0..index.process_count).collect()
            && impact_positions == (0..index.impact_count).collect(),
        "historical_axis_positions"
    );
    let root = context.output.join(spec.snapshot_id.to_string());
    private_directory(&root)?;
    let release_bytes = read_bound(context.input, &spec.original_release)?;
    ensure!(
        original
            .release_evidence_artifact
            .as_ref()
            .is_some_and(|r| r.sha256 == spec.original_release.sha256),
        "historical_original_release_link"
    );
    let temporary = tempfile::Builder::new()
        .prefix("release-")
        .tempfile_in(&root)?;
    fs::write(temporary.path(), &release_bytes)?;
    let source_bytes = read_bound(context.input, &spec.source_closure)?;
    let mut release = match snapshot_artifacts::decode_snapshot_release_evidence_artifact(
        temporary.path(),
        original.snapshot_id,
    )? {
        DecodedSnapshotReleaseEvidence::Linked(e) => {
            ensure!(
                e.source_closure_artifact.sha256 == spec.source_closure.sha256,
                "historical_source_link"
            );
            CompiledReleaseEvidence {
                processes: e.processes,
                inventory_exchanges: e.inventory_exchanges,
                technosphere_edges: e.technosphere_edges,
                biosphere_edges: e.biosphere_edges,
                source_datasets: Vec::new(),
                source_reference_provenance: e.source_reference_provenance,
            }
        }
        DecodedSnapshotReleaseEvidence::Legacy(e) => e,
    };
    release.source_datasets = source_datasets(&source_bytes)?;
    crate::calculation_bundle::validate_source_datasets(&release)?;
    ensure!(
        release.processes.len() == usize::try_from(index.process_count)?
            && release.processes.iter().all(|p| index
                .process_map
                .iter()
                .any(|m| m.process_index == p.process_idx
                    && m.process_id == p.process_id
                    && m.process_version == p.process_version)),
        "historical_release_process_axis"
    );
    let (model, flow_axis) =
        projected_model(&original.payload, &index, &release, spec.snapshot_id)?;
    let mut config = original.config;
    config.calculation_fingerprint = Some(context.fingerprint.clone());
    config.lcia_selection_policy = Some(crate::lcia_nonregional::POLICY.into());
    config.lcia_defaults_sha256 = None;
    index.snapshot_id = spec.snapshot_id;
    match (
        index.calculation_evidence.is_some(),
        &spec.calculation_evidence,
    ) {
        (true, Some(bound)) => {
            let new: crate::calculation_evidence::LcaCalculationEvidence =
                serde_json::from_slice(&read_bound(context.input, bound)?)?;
            let prior = index
                .calculation_evidence
                .as_ref()
                .context("historical_prior_evidence")?;
            ensure!(
                new.schema_version == prior.schema_version
                    && new.scope_manifest_sha256 == prior.scope_manifest_sha256
                    && new.lcia_method_factor_source == prior.lcia_method_factor_source,
                "historical_source_evidence_changed"
            );
            let source = &new.lcia_method_factor_source;
            let coverage = &new.lcia_factor_coverage;
            ensure!(
                coverage.source_snapshot_sha256 == source.source_snapshot_sha256
                    && coverage.method_manifest_sha256 == source.method_manifest_sha256
                    && coverage.factor_manifest_sha256 == source.factor_manifest_sha256
                    && coverage.method_identity_manifest_sha256
                        == source.method_identity_manifest_sha256,
                "historical_coverage_source_mismatch"
            );
            crate::calculation_evidence::ensure_no_fatal_lcia_coverage_counts(&coverage.counts)?;
            index.calculation_evidence = Some(new);
        }
        (false, None) => {}
        _ => anyhow::bail!("historical_evidence_generation_mode"),
    }
    let mut coverage = original.coverage;
    coverage.matrix_scale.flow_count = i64::from(model.flow_count);
    coverage.matrix_scale.b_nnz = i64::try_from(model.biosphere_entries.len())?;
    coverage.matrix_scale.c_nnz = i64::try_from(model.characterization_factors.len())?;
    let mut files = Vec::new();
    file(
        context,
        &root,
        "snapshot/biosphere-axis.json",
        "biosphere_axis",
        &canonical(&flow_axis)?,
        &mut files,
    )?;
    if let Some(bound) = &spec.coverage_gaps {
        let gap = read_bound(context.input, bound)?;
        let row = file(
            context,
            &root,
            "snapshot/lcia-uncharacterized-v2.jsonl",
            "coverage_gaps",
            &gap,
            &mut files,
        )?;
        let reference = index
            .calculation_evidence
            .as_ref()
            .and_then(|e| e.lcia_factor_coverage.uncharacterized_evidence.as_ref())
            .context("historical_gap_evidence")?;
        let rows = gap
            .split(|b| *b == b'\n')
            .filter(|line| !line.is_empty())
            .count();
        ensure!(
            reference.artifact_url == row["url"].as_str().context("historical_gap_url")?
                && reference.artifact_sha256 == bound.sha256
                && reference.record_count == u64::try_from(rows)?,
            "historical_gap_binding"
        );
    }
    ensure!(
        index.calculation_evidence.as_ref().is_none_or(|e| e
            .lcia_factor_coverage
            .uncharacterized_evidence
            .is_none()
            || spec.coverage_gaps.is_some()),
        "historical_missing_gap_file"
    );
    let source_file = file(
        context,
        &root,
        "snapshot/source-closure.json.zst",
        "source_closure",
        &source_bytes,
        &mut files,
    )?;
    let source_ref = linked(
        &source_file,
        "snapshot-source-closure-json-zstd:v1",
        "application/zstd",
    )?;
    let new_release = snapshot_artifacts::encode_snapshot_release_evidence_artifact(
        spec.snapshot_id,
        &release,
        &source_ref,
    )?;
    let release_file = file(
        context,
        &root,
        "snapshot/release-evidence.json.zst",
        "release_evidence",
        &fs::read(new_release.path())?,
        &mut files,
    )?;
    let snapshot = snapshot_artifacts::encode_snapshot_artifact_with_links(
        spec.snapshot_id,
        config.clone(),
        coverage.clone(),
        &model,
        None,
        Some(linked(
            &release_file,
            new_release.format,
            new_release.content_type,
        )?),
    )?;
    file(
        context,
        &root,
        "snapshot/sparse.h5",
        "snapshot",
        &snapshot.bytes,
        &mut files,
    )?;
    file(
        context,
        &root,
        "snapshot/snapshot-index-v1.json",
        "snapshot_index",
        &serde_json::to_vec(&index)?,
        &mut files,
    )?;
    let solver = crate::calculation_contract::solver(512 * 1024 * 1024, 8.0);
    solver.prepare(&model, NumericOptions::default())?;
    let jobs = packet
        .get("jobs")
        .and_then(Value::as_array)
        .context("historical_original_requests")?;
    let mut seen = BTreeSet::new();
    let mut receipts = Vec::new();
    for original_job in jobs {
        let tag = original_job["record_tag"]
            .as_str()
            .context("historical_record_tag")?;
        let intent = spec
            .records
            .get(tag)
            .context("historical_record_not_in_plan")?;
        ensure!(seen.insert(tag), "historical_duplicate_record");
        let request = &original_job["request"];
        ensure!(
            request["snapshot_id"] == original.snapshot_id.to_string()
                && request["job_id"] == intent.original_job_id.to_string(),
            "historical_original_request_identity"
        );
        let old_result = read_bound(context.input, &intent.original_result)?;
        ensure!(
            intent.original_result.sha256 == original_job["original_result_sha256"],
            "historical_original_result_reference"
        );
        let old = super::hdf5_input::envelope(&old_result, &root, "hdf5:v1")?;
        ensure!(
            old["snapshot_id"] == original.snapshot_id.to_string()
                && old["job_id"] == request["job_id"],
            "historical_original_result_identity"
        );
        let flags = &request["solve"];
        let jid = intent.job_id;
        let mut bundle_ref = Value::Null;
        let mut query_ref = Value::Null;
        let result = match request["type"].as_str() {
            Some("solve_one") => {
                validate_original_single(&old, request, index.impact_count)?;
                let rhs: Vec<f64> = serde_json::from_value(request["rhs"].clone())?;
                ensure!(
                    rhs.len() == usize::try_from(model.process_count)?
                        && rhs.iter().all(|v| v.is_finite()),
                    "historical_demand_axis"
                );
                let solution = solver.solve_one(
                    spec.snapshot_id,
                    NumericOptions::default(),
                    &rhs,
                    SolveOptions {
                        return_x: flags["return_x"].as_bool().unwrap_or(false),
                        return_g: flags["return_g"].as_bool().unwrap_or(false),
                        return_h: flags["return_h"].as_bool().unwrap_or(true),
                    },
                )?;
                let encoded =
                    artifacts::encode_solve_one_artifact(spec.snapshot_id, jid, &solution)?;
                file(
                    context,
                    &root,
                    &format!("jobs/{jid}/result.h5"),
                    "result",
                    &encoded.bytes,
                    &mut files,
                )?
            }
            Some("solve_all_unit") => {
                let material = spec
                    .original_method_material
                    .get(tag)
                    .context("historical_original_method_material")?;
                let original_query = read_bound(context.input, &material.query)?;
                validate_original_all_unit(
                    &old,
                    &original_query,
                    &material.query.sha256,
                    &material.manifest.sha256,
                    request,
                )?;
                let source = BoundMethodSet::from_original(
                    &original_query,
                    &material.query.sha256,
                    &read_bound(context.input, &material.manifest)?,
                    &material.manifest.sha256,
                    &OriginalBundleBinding {
                        snapshot_id: original.snapshot_id,
                        job_id: intent.original_job_id,
                        snapshot_sha256: &spec.original_snapshot.sha256,
                        process_count: usize::try_from(index.process_count)?,
                        method_count: usize::try_from(index.impact_count)?,
                    },
                )?;
                let mut writer = CalculationBundleWriter::new(
                    jid,
                    spec.snapshot_id,
                    snapshot.sha256.clone(),
                    usize::try_from(model.flow_count)?,
                    config.clone(),
                    coverage.clone(),
                    &index,
                    &release,
                )?;
                for first in (0..usize::try_from(model.process_count)?).step_by(256) {
                    let last = (first + 256).min(usize::try_from(model.process_count)?);
                    let mut values = Vec::new();
                    for i in first..last {
                        let mut rhs = vec![0.0; usize::try_from(model.process_count)?];
                        rhs[i] = 1.0;
                        values.push(solver.solve_one(
                            spec.snapshot_id,
                            NumericOptions::default(),
                            &rhs,
                            SolveOptions {
                                return_x: true,
                                return_g: false,
                                return_h: true,
                            },
                        )?);
                    }
                    writer.write_result_chunk(first, &values)?;
                }
                let bundle = writer.finish_for_historical_source(source)?;
                let prefix = format!("calculation-bundles/{jid}/{}", bundle.bundle_content_hash);
                for f in &bundle.artifacts {
                    file(
                        context,
                        &root,
                        &format!("{prefix}/{}", f.metadata.path),
                        &f.metadata.kind,
                        &fs::read(&f.local_path)?,
                        &mut files,
                    )?;
                }
                let manifest = file(
                    context,
                    &root,
                    &format!("{prefix}/calculation-bundle.json"),
                    "calculation_bundle",
                    &fs::read(&bundle.manifest_path)?,
                    &mut files,
                )?;
                let reference = CalculationBundleArtifactRef {
                    schema_version: bundle.manifest.schema_version.clone(),
                    calculation_id: jid,
                    bundle_content_hash: bundle.bundle_content_hash,
                    manifest_url: manifest["url"]
                        .as_str()
                        .context("historical_manifest_url")?
                        .into(),
                    manifest_sha256: bundle.manifest_sha256,
                    manifest_byte_size: bundle.manifest_byte_size,
                    artifact_count: bundle.artifacts.len(),
                    downloads: Vec::new(),
                };
                bundle_ref = serde_json::to_value(&reference)?;
                let query = artifacts::encode_solve_all_unit_query_artifact(
                    spec.snapshot_id,
                    jid,
                    &bundle.manifest,
                    &reference,
                )?;
                let q = file(
                    context,
                    &root,
                    &format!("jobs/{jid}/solve_all_unit_query.json"),
                    "query_index",
                    &query.bytes,
                    &mut files,
                )?;
                query_ref = json!({"artifactUrl":q["url"],"artifactSha256":query.sha256,"artifactByteSize":query.bytes.len(),"artifactFormat":query.format});
                let encoded = artifacts::encode_solve_all_unit_result_descriptor(
                    spec.snapshot_id,
                    jid,
                    &reference,
                    query_ref.clone(),
                )?;
                file(
                    context,
                    &root,
                    &format!("jobs/{jid}/solve_all_unit.h5"),
                    "result",
                    &encoded.bytes,
                    &mut files,
                )?
            }
            _ => anyhow::bail!("historical_job_kind"),
        };
        receipts.push(json!({"recordTag":tag,"snapshotId":spec.snapshot_id,"jobId":jid,"workerJobId":intent.worker_job_id,"resultId":intent.result_id,"originalResultSha256":intent.original_result.sha256,"result":result,"bundle":bundle_ref,"queryIndex":query_ref,"registered":false,"uploaded":false}));
    }
    ensure!(
        seen.len() == spec.records.len(),
        "historical_missing_request"
    );
    let receipt = json!({"snapshotId":spec.snapshot_id,"sourceSnapshotTag":spec.source_snapshot_tag,"fingerprint":context.fingerprint,"files":files,"records":receipts,"config":config});
    write_new(&root.join("receipt.json"), &canonical(&receipt)?)?;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn original_single_version_and_h_are_required_without_replaying_numerics() {
        let request = json!({"solve":{"return_h":true}});
        assert!(
            validate_original_single(&json!({"version":1,"payload":{"h":[0.0,1.0]}}), &request, 2)
                .is_ok()
        );
        for old in [
            json!({"version":2,"payload":{"h":[0.0,1.0]}}),
            json!({"version":1,"payload":{"h":[0.0]}}),
            json!({"version":1,"payload":{"h":[0.0,"not-number"]}}),
        ] {
            assert!(validate_original_single(&old, &request, 2).is_err());
        }
    }
    #[test]
    fn old_descriptor_must_bind_the_exact_query_manifest_and_calculation() {
        let query = json!({"jobId":"original","calculationBundle":{"calculationId":"original","manifestSha256":"manifest"}});
        let old = json!({"version":2,"payload":{"query_index":{"artifactSha256":"query"},"canonical_result":query["calculationBundle"]}});
        let bytes = serde_json::to_vec(&query).unwrap();
        let job = json!({"job_id":"original"});
        assert!(validate_original_all_unit(&old, &bytes, "query", "manifest", &job).is_ok());
        assert!(
            validate_original_all_unit(&old, &bytes, "changed-query", "manifest", &job).is_err()
        );
        assert!(
            validate_original_all_unit(&old, &bytes, "query", "changed-manifest", &job).is_err()
        );
        assert!(
            validate_original_all_unit(
                &old,
                &bytes,
                "query",
                "manifest",
                &json!({"job_id":"other"})
            )
            .is_err()
        );
    }
}
