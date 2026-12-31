//! Standalone local Model calculation. No server credentials, queue or provider discovery.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, ensure};
use clap::Parser;
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use solver_worker::{
    static_lcia_cache::{
        load_verified_static_lcia_bundle_dir, load_verified_static_lcia_methods_dir,
        read_regular_file_bounded, verify_static_lcia_metadata_dir,
    },
    static_lcia_index::{verify_static_lcia_index_if_present, write_static_lcia_index},
    study::{
        VerifiedBundleCatalog, VerifiedMethods, artifact_bytes,
        contracts::DatasetRef,
        library_sparse,
        local::{self, ModelInput},
        local_analysis,
    },
};
use uuid::Uuid;

const BATCH_SCHEMA_VERSION: &str = "lca.model-batch-input.v1";
const MAX_BATCH_ITEMS: usize = 1024;
const MAX_BATCH_JOBS: usize = 64;
const MAX_BATCH_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
const MAX_BATCH_TOTAL_INPUT_BYTES: u64 = 128 * 1024 * 1024;
const MAX_SINGLE_INPUT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_ANALYSIS_INPUT_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Parser)]
#[allow(clippy::struct_excessive_bools)]
#[command(
    version,
    about = "Calculate a complete local Model input without database or queue access"
)]
struct Args {
    #[arg(long)]
    input: Option<PathBuf>,
    #[arg(long)]
    batch: Option<PathBuf>,
    #[arg(long)]
    jobs: Option<usize>,
    #[arg(long)]
    static_cache: Option<PathBuf>,
    #[arg(long)]
    output_dir: Option<PathBuf>,
    #[arg(long)]
    output: Option<PathBuf>,
    #[arg(long)]
    library_dir: Option<PathBuf>,
    #[arg(long)]
    process_id: Option<String>,
    #[arg(long)]
    check: bool,
    #[arg(long)]
    verify_full: bool,
    #[arg(long)]
    build_index: bool,
    #[arg(long)]
    preflight: bool,
    #[arg(long)]
    library_compile: bool,
    #[arg(long)]
    library_export_lci: bool,
    #[arg(long)]
    analyze_local: bool,
    #[arg(long)]
    describe: bool,
    #[arg(long, default_value_t = 4 * 1024 * 1024)]
    max_input_bytes: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BatchManifest {
    schema_version: String,
    items: Vec<BatchItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BatchItem {
    id: String,
    input: PathBuf,
    output_dir: PathBuf,
    max_input_bytes: Option<u64>,
}

struct ResolvedBatchItem {
    id: String,
    input_path: PathBuf,
    output_dir: PathBuf,
    max_input_bytes: u64,
}

enum PreparedBatchItem {
    Ready {
        id: String,
        bytes: Vec<u8>,
        input: Box<ModelInput>,
        output_dir: PathBuf,
    },
    Failed {
        id: String,
        output_dir: PathBuf,
        error: String,
    },
}

fn capabilities() -> Value {
    json!({
        "batch": true,
        "indexedCache": true,
        "preflight": true,
        "verifyFull": true,
        "librarySparse": true,
        "analyzeLocal": true,
    })
}

fn path_display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn resolve_relative(base_dir: &Path, target: &Path) -> PathBuf {
    if target.is_absolute() {
        target.to_path_buf()
    } else {
        base_dir.join(target)
    }
}

fn load_model_input(
    input_path: &Path,
    max_input_bytes: u64,
) -> anyhow::Result<(Vec<u8>, ModelInput)> {
    ensure!(max_input_bytes > 0, "local_input_bytes_limit");
    let effective_limit = max_input_bytes.min(MAX_SINGLE_INPUT_BYTES);
    let bytes = read_regular_file_bounded(input_path, effective_limit, None, false)
        .map_err(|_| anyhow::anyhow!("local_input_bytes_limit"))?;
    let input: ModelInput = solver_worker::study::json::from_slice(&bytes)?;
    input.limits.bounds()?;
    Ok((bytes, input))
}

fn parse_item_methods(input: &ModelInput) -> anyhow::Result<Vec<Uuid>> {
    let mut ids = Vec::with_capacity(input.methods.len());
    for method in &input.methods {
        ids.push(Uuid::parse_str(&method.id).context("study_exact_method_missing")?);
    }
    Ok(ids)
}

fn canonicalize_output_target(path: &Path) -> anyhow::Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut existing = absolute.as_path();
    let mut tail = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        let Some(parent) = existing.parent() else {
            break;
        };
        existing = parent;
    }
    let mut resolved = if existing.as_os_str().is_empty() {
        std::env::current_dir()?
    } else {
        std::fs::canonicalize(existing)?
    };
    for part in tail.into_iter().rev() {
        resolved.push(part);
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        resolved = PathBuf::from(resolved.to_string_lossy().to_lowercase());
    }
    Ok(resolved)
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let is_single_run =
        args.input.is_some() && !args.preflight && !args.library_compile && !args.analyze_local;
    let mode_count = usize::from(args.describe)
        + usize::from(args.check)
        + usize::from(args.build_index)
        + usize::from(args.batch.is_some())
        + usize::from(args.preflight)
        + usize::from(args.library_compile)
        + usize::from(args.library_export_lci)
        + usize::from(args.analyze_local)
        + usize::from(is_single_run);
    ensure!(mode_count <= 1, "local_mode_conflict");
    ensure!(!args.verify_full || args.check, "local_mode_conflict");
    ensure!(
        args.jobs.is_none() || args.batch.is_some(),
        "local_mode_conflict"
    );
    ensure!(
        args.library_dir.is_none() || args.library_export_lci,
        "local_mode_conflict"
    );
    ensure!(
        args.process_id.is_none() || args.library_export_lci,
        "local_mode_conflict"
    );
    ensure!(
        args.output.is_none() || args.library_export_lci || args.analyze_local,
        "local_mode_conflict"
    );

    if args.describe {
        ensure!(
            args.output_dir.is_none() && args.static_cache.is_none(),
            "local_mode_conflict"
        );
        println!(
            "{}",
            json!({
                "schemaVersion": 1,
                "engine": "tiangong-native",
                "engineVersion": env!("CARGO_PKG_VERSION"),
                "profile": local::PROFILE,
                "inputSchema": "lca.model-input.v1",
                "characterization": "method-defined-sparse",
                "capabilities": capabilities(),
                "limits": local::LocalLimits::default()
            })
        );
        return Ok(());
    }

    if args.check {
        ensure!(args.output_dir.is_none(), "local_mode_conflict");
        return run_check(args.static_cache, args.verify_full);
    }

    if args.build_index {
        ensure!(args.output_dir.is_none(), "local_mode_conflict");
        return run_build_index(args.static_cache);
    }

    if args.preflight {
        ensure!(args.output_dir.is_none(), "local_mode_conflict");
        return run_preflight(args.input, args.static_cache, args.max_input_bytes);
    }

    if args.library_compile {
        ensure!(args.static_cache.is_none(), "local_mode_conflict");
        return run_library_compile(args.input, args.output_dir);
    }

    if args.library_export_lci {
        ensure!(args.output_dir.is_none(), "local_mode_conflict");
        return run_library_export_lci(
            args.library_dir,
            args.process_id,
            args.output,
            args.static_cache,
        );
    }

    if args.analyze_local {
        ensure!(args.output_dir.is_none(), "local_mode_conflict");
        return run_analyze_local(
            args.input,
            args.static_cache,
            args.output,
            args.max_input_bytes,
        );
    }

    if let Some(batch_path) = args.batch {
        ensure!(args.output_dir.is_none(), "local_mode_conflict");
        let jobs = args.jobs.unwrap_or(1);
        ensure!((1..=MAX_BATCH_JOBS).contains(&jobs), "local_jobs_invalid");
        return run_batch(&batch_path, args.static_cache, args.max_input_bytes, jobs);
    }

    run_single(
        args.input,
        args.output_dir,
        args.static_cache,
        args.max_input_bytes,
    )
}

fn run_library_compile(
    input_opt: Option<PathBuf>,
    output_dir_opt: Option<PathBuf>,
) -> anyhow::Result<()> {
    let input_path = input_opt.ok_or_else(|| anyhow::anyhow!("local_input_required"))?;
    let output_dir = output_dir_opt.ok_or_else(|| anyhow::anyhow!("local_output_required"))?;
    let summary = library_sparse::compile_library_from_path(
        &input_path,
        &output_dir,
        library_sparse::DEFAULT_LIBRARY_MAX_MEMORY_BYTES,
    )?;
    println!("{}", serde_json::to_string(&summary)?);
    Ok(())
}

fn run_library_export_lci(
    library_dir_opt: Option<PathBuf>,
    process_id_opt: Option<String>,
    output_opt: Option<PathBuf>,
    cache_opt: Option<PathBuf>,
) -> anyhow::Result<()> {
    let library_dir =
        library_dir_opt.ok_or_else(|| anyhow::anyhow!("local_library_dir_required"))?;
    let process_id = process_id_opt.ok_or_else(|| anyhow::anyhow!("local_process_id_required"))?;
    let output_path = output_opt.ok_or_else(|| anyhow::anyhow!("local_output_required"))?;
    let methods = if let Some(cache_directory) = cache_opt {
        let request = solver_worker::calculation_evidence::method_factor_source_contract_fixture();
        let meta = verify_static_lcia_metadata_dir(&cache_directory, &request)?;
        let refs: Vec<DatasetRef> = meta
            .methods
            .iter()
            .map(|m| DatasetRef {
                id: m.method_id.to_string(),
                version: m.method_version.clone(),
            })
            .collect();
        let needed: BTreeSet<Uuid> = meta.methods.iter().map(|m| m.method_id).collect();
        let bundle = load_verified_static_lcia_methods_dir(&cache_directory, &request, &needed)?;
        Some(VerifiedMethods::from_static_without_catalog(
            &bundle, &refs,
        )?)
    } else {
        None
    };
    let summary = library_sparse::export_lci(
        &library_dir,
        &process_id,
        &output_path,
        methods.as_ref(),
        library_sparse::DEFAULT_LIBRARY_MAX_MEMORY_BYTES,
    )?;
    println!("{}", serde_json::to_string(&summary)?);
    Ok(())
}

fn run_analyze_local(
    input_opt: Option<PathBuf>,
    cache_opt: Option<PathBuf>,
    output_opt: Option<PathBuf>,
    max_input_bytes: u64,
) -> anyhow::Result<()> {
    let input_path = input_opt.ok_or_else(|| anyhow::anyhow!("local_input_required"))?;
    let cache_directory =
        cache_opt.ok_or_else(|| anyhow::anyhow!("local_static_cache_required"))?;
    ensure!(max_input_bytes > 0, "local_input_bytes_limit");
    let effective_limit = max_input_bytes.min(MAX_ANALYSIS_INPUT_BYTES);
    let bytes = read_regular_file_bounded(&input_path, effective_limit, None, false)
        .map_err(|_| anyhow::anyhow!("local_input_bytes_limit"))?;
    let input: local_analysis::LocalAnalysisInput = serde_json::from_slice(&bytes)?;
    let needed_methods = local_analysis::collect_method_uuids(&input)?;
    let request = solver_worker::calculation_evidence::method_factor_source_contract_fixture();
    let cache = load_verified_static_lcia_methods_dir(&cache_directory, &request, &needed_methods)?;
    let result = local_analysis::execute_local_analysis(&input, |refs| {
        VerifiedMethods::from_static_without_catalog(&cache, refs)
    })?;
    let encoded = serde_json::to_vec_pretty(&result)?;
    if let Some(output_path) = output_opt {
        let parent = output_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        std::io::Write::write_all(&mut temp, &encoded)?;
        temp.persist(&output_path)
            .map_err(|e| anyhow::anyhow!("local_output_persist_failed: {}", e.error))?;
    }
    println!("{}", String::from_utf8(encoded)?);
    Ok(())
}

fn run_check(cache_opt: Option<PathBuf>, verify_full: bool) -> anyhow::Result<()> {
    let cache_directory =
        cache_opt.ok_or_else(|| anyhow::anyhow!("local_static_cache_required"))?;
    let request = solver_worker::calculation_evidence::method_factor_source_contract_fixture();
    let meta = verify_static_lcia_metadata_dir(&cache_directory, &request)?;
    let method_count = if verify_full {
        load_verified_static_lcia_bundle_dir(&cache_directory, &request)?
            .methods
            .len()
    } else {
        meta.methods.len()
    };
    let indexed = verify_static_lcia_index_if_present(
        &cache_directory,
        &meta.source_evidence.bundle_manifest_sha256,
        &meta.manifest,
    )?;
    println!(
        "{}",
        json!({
            "schemaVersion": 1,
            "status": "ready",
            "engine": "tiangong-native",
            "engineVersion": env!("CARGO_PKG_VERSION"),
            "profile": local::PROFILE,
            "inputSchema": "lca.model-input.v1",
            "characterization": "method-defined-sparse",
            "methodCount": method_count,
            "indexed": indexed,
            "verifiedFull": verify_full,
            "capabilities": capabilities(),
            "limits": local::LocalLimits::default()
        })
    );
    Ok(())
}

fn run_build_index(cache_opt: Option<PathBuf>) -> anyhow::Result<()> {
    let cache_directory =
        cache_opt.ok_or_else(|| anyhow::anyhow!("local_static_cache_required"))?;
    let request = solver_worker::calculation_evidence::method_factor_source_contract_fixture();
    let meta = verify_static_lcia_metadata_dir(&cache_directory, &request)?;
    let cache = load_verified_static_lcia_bundle_dir(&cache_directory, &request)?;
    let index_path = write_static_lcia_index(&cache_directory, &cache, &meta.manifest)?;
    let factor_count: usize = cache.factors_by_method.values().map(Vec::len).sum();
    println!(
        "{}",
        json!({
            "schemaVersion": 1,
            "status": "indexed",
            "engine": "tiangong-native",
            "engineVersion": env!("CARGO_PKG_VERSION"),
            "profile": local::PROFILE,
            "indexPath": path_display(&index_path),
            "methodCount": cache.methods.len(),
            "factorCount": factor_count,
            "capabilities": capabilities(),
        })
    );
    Ok(())
}

fn error_code(message: &str) -> &str {
    message
        .split(|c: char| c.is_whitespace() || c == ':')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("local_preflight_blocked")
}

fn run_preflight(
    input_opt: Option<PathBuf>,
    cache_opt: Option<PathBuf>,
    max_input_bytes: u64,
) -> anyhow::Result<()> {
    let input_path = input_opt.ok_or_else(|| anyhow::anyhow!("local_input_required"))?;
    let cache_directory =
        cache_opt.ok_or_else(|| anyhow::anyhow!("local_static_cache_required"))?;
    ensure!(max_input_bytes > 0, "local_input_bytes_limit");
    let effective_limit = max_input_bytes.min(MAX_SINGLE_INPUT_BYTES);
    let bytes = read_regular_file_bounded(&input_path, effective_limit, None, false)
        .map_err(|_| anyhow::anyhow!("local_input_bytes_limit"))?;
    let request = solver_worker::calculation_evidence::method_factor_source_contract_fixture();
    let meta = verify_static_lcia_metadata_dir(&cache_directory, &request)?;
    let all_manifest_methods: BTreeSet<Uuid> = meta
        .manifest
        .methods
        .iter()
        .map(|entry| entry.method_id)
        .collect();

    let outcome = (|| -> anyhow::Result<(f64, local::PreflightReport)> {
        let input: ModelInput = solver_worker::study::json::from_slice(&bytes)?;
        input.limits.bounds()?;
        let needed_methods: BTreeSet<Uuid> = parse_item_methods(&input)?.into_iter().collect();
        for method_id in &needed_methods {
            ensure!(
                all_manifest_methods.contains(method_id),
                "study_exact_method_missing: {method_id}"
            );
        }
        let cache = load_verified_static_lcia_methods_dir(
            &cache_directory,
            &request,
            &all_manifest_methods,
        )?;
        let methods = VerifiedMethods::from_static(&cache, &input.methods)?;
        let report = local::preflight(&bytes, &input, &methods)?;
        Ok((input.amount, report))
    })();

    match outcome {
        Ok((amount, report)) => {
            println!(
                "{}",
                json!({
                    "schemaVersion": 1,
                    "status": "ready",
                    "engine": "tiangong-native",
                    "engineVersion": env!("CARGO_PKG_VERSION"),
                    "profile": local::PROFILE,
                    "amount": amount,
                    "report": report,
                    "blockers": [],
                    "capabilities": capabilities(),
                })
            );
            Ok(())
        }
        Err(error) => {
            let message = error.to_string();
            let code = error_code(&message);
            println!(
                "{}",
                json!({
                    "schemaVersion": 1,
                    "status": "blocked",
                    "engine": "tiangong-native",
                    "engineVersion": env!("CARGO_PKG_VERSION"),
                    "profile": local::PROFILE,
                    "blockers": [{
                        "code": code,
                        "message": message,
                    }],
                    "capabilities": capabilities(),
                })
            );
            anyhow::bail!("local_preflight_blocked");
        }
    }
}

fn run_single(
    input_opt: Option<PathBuf>,
    output_opt: Option<PathBuf>,
    cache_opt: Option<PathBuf>,
    max_input_bytes: u64,
) -> anyhow::Result<()> {
    let input_path = input_opt.ok_or_else(|| anyhow::anyhow!("local_input_required"))?;
    let output_dir = output_opt.ok_or_else(|| anyhow::anyhow!("local_output_required"))?;
    ensure!(!output_dir.exists(), "local_output_exists");
    let (bytes, input) = load_model_input(&input_path, max_input_bytes)?;
    let needed_methods: BTreeSet<Uuid> = parse_item_methods(&input)?.into_iter().collect();
    let cache_directory =
        cache_opt.ok_or_else(|| anyhow::anyhow!("local_static_cache_required"))?;
    let request = solver_worker::calculation_evidence::method_factor_source_contract_fixture();
    let meta = verify_static_lcia_metadata_dir(&cache_directory, &request)?;
    let all_manifest_methods: BTreeSet<Uuid> = meta
        .manifest
        .methods
        .iter()
        .map(|entry| entry.method_id)
        .collect();
    for method_id in &needed_methods {
        ensure!(
            all_manifest_methods.contains(method_id),
            "study_exact_method_missing: {method_id}"
        );
    }
    let cache =
        load_verified_static_lcia_methods_dir(&cache_directory, &request, &all_manifest_methods)?;
    let methods = VerifiedMethods::from_static(&cache, &input.methods)?;
    let prepared = local::prepare(&bytes, &input, &methods)?;
    let result = local::execute_with_methods(&prepared, &methods)?;
    let summary = write_run_files(&output_dir, &bytes, &input, &prepared, &result)?;
    println!("{summary}");
    Ok(())
}

fn load_batch_items(
    batch_path: &Path,
    default_max_input_bytes: u64,
) -> anyhow::Result<Vec<ResolvedBatchItem>> {
    let manifest_bytes =
        read_regular_file_bounded(batch_path, MAX_BATCH_MANIFEST_BYTES, None, false)
            .map_err(|_| anyhow::anyhow!("local_batch_manifest_invalid"))?;
    let manifest: BatchManifest = serde_json::from_slice(&manifest_bytes)?;
    ensure!(
        manifest.schema_version == BATCH_SCHEMA_VERSION,
        "local_batch_schema_invalid"
    );
    ensure!(
        !manifest.items.is_empty() && manifest.items.len() <= MAX_BATCH_ITEMS,
        "local_batch_items_invalid"
    );
    let base_dir = batch_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let mut seen_ids = BTreeSet::new();
    let mut output_keys: Vec<PathBuf> = Vec::with_capacity(manifest.items.len());
    let mut resolved = Vec::with_capacity(manifest.items.len());
    for item in manifest.items {
        ensure!(!item.id.trim().is_empty(), "local_batch_item_id_invalid");
        ensure!(seen_ids.insert(item.id.clone()), "local_batch_duplicate_id");
        let input_path = resolve_relative(base_dir, &item.input);
        let output_dir = resolve_relative(base_dir, &item.output_dir);
        ensure!(!output_dir.exists(), "local_output_exists");
        let output_key = canonicalize_output_target(&output_dir)?;
        for existing_key in &output_keys {
            ensure!(
                existing_key != &output_key
                    && !existing_key.starts_with(&output_key)
                    && !output_key.starts_with(existing_key),
                "local_batch_duplicate_output"
            );
        }
        output_keys.push(output_key);
        let limit = item.max_input_bytes.unwrap_or(default_max_input_bytes);
        ensure!(limit > 0, "local_input_bytes_limit");
        resolved.push(ResolvedBatchItem {
            id: item.id,
            input_path,
            output_dir,
            max_input_bytes: limit,
        });
    }
    Ok(resolved)
}

fn prepare_batch_items(
    resolved: Vec<ResolvedBatchItem>,
    manifest_method_ids: &BTreeSet<Uuid>,
) -> anyhow::Result<(Vec<PreparedBatchItem>, BTreeSet<Uuid>)> {
    let mut total_bytes = 0_u64;
    let mut needed_methods = BTreeSet::new();
    let mut prepared = Vec::with_capacity(resolved.len());
    for item in resolved {
        let (bytes, input) = load_model_input(&item.input_path, item.max_input_bytes)?;
        total_bytes = total_bytes
            .checked_add(u64::try_from(bytes.len())?)
            .ok_or_else(|| anyhow::anyhow!("local_batch_input_budget_exceeded"))?;
        ensure!(
            total_bytes <= MAX_BATCH_TOTAL_INPUT_BYTES,
            "local_batch_input_budget_exceeded"
        );
        match parse_item_methods(&input) {
            Ok(method_ids) => {
                if let Some(missing) = method_ids
                    .iter()
                    .find(|method_id| !manifest_method_ids.contains(method_id))
                {
                    prepared.push(PreparedBatchItem::Failed {
                        id: item.id,
                        output_dir: item.output_dir,
                        error: format!("study_exact_method_missing: {missing}"),
                    });
                } else {
                    needed_methods.extend(method_ids);
                    prepared.push(PreparedBatchItem::Ready {
                        id: item.id,
                        bytes,
                        input: Box::new(input),
                        output_dir: item.output_dir,
                    });
                }
            }
            Err(error) => {
                prepared.push(PreparedBatchItem::Failed {
                    id: item.id,
                    output_dir: item.output_dir,
                    error: error.to_string(),
                });
            }
        }
    }
    Ok((prepared, needed_methods))
}

fn execute_one_item(
    item: &PreparedBatchItem,
    cache: Option<&solver_worker::static_lcia_cache::VerifiedStaticLciaBundle>,
    batch_catalog: Option<&VerifiedBundleCatalog<'_>>,
) -> Value {
    match item {
        PreparedBatchItem::Failed {
            id,
            output_dir,
            error,
        } => json!({
            "id": id,
            "status": "failed",
            "outputDirectory": path_display(output_dir),
            "error": error,
        }),
        PreparedBatchItem::Ready {
            id,
            bytes,
            input,
            output_dir,
        } => {
            let outcome = (|| -> anyhow::Result<Value> {
                let methods = if let Some(verified) = batch_catalog {
                    verified.select_methods(&input.methods)?
                } else {
                    let bundle = cache.context("local_static_cache_required")?;
                    VerifiedMethods::from_static_without_catalog(bundle, &input.methods)?
                };
                let prepared = local::prepare(bytes, input, &methods)?;
                let result = local::execute_with_methods(&prepared, &methods)?;
                write_run_files(output_dir, bytes, input, &prepared, &result)
            })();
            match outcome {
                Ok(summary) => json!({
                    "id": id,
                    "status": "completed",
                    "outputDirectory": path_display(output_dir),
                    "summary": summary,
                }),
                Err(error) => json!({
                    "id": id,
                    "status": "failed",
                    "outputDirectory": path_display(output_dir),
                    "error": error.to_string(),
                }),
            }
        }
    }
}

fn run_batch(
    batch_path: &Path,
    cache_opt: Option<PathBuf>,
    default_max_input_bytes: u64,
    jobs: usize,
) -> anyhow::Result<()> {
    let resolved = load_batch_items(batch_path, default_max_input_bytes)?;
    let cache_directory =
        cache_opt.ok_or_else(|| anyhow::anyhow!("local_static_cache_required"))?;
    let request = solver_worker::calculation_evidence::method_factor_source_contract_fixture();
    let meta = verify_static_lcia_metadata_dir(&cache_directory, &request)?;
    let manifest_method_ids: BTreeSet<Uuid> = meta
        .manifest
        .methods
        .iter()
        .map(|entry| entry.method_id)
        .collect();
    let (items, needed_methods) = prepare_batch_items(resolved, &manifest_method_ids)?;
    let cache = if needed_methods.is_empty() {
        None
    } else {
        Some(load_verified_static_lcia_methods_dir(
            &cache_directory,
            &request,
            &manifest_method_ids,
        )?)
    };
    let batch_catalog = cache
        .as_ref()
        .map(VerifiedBundleCatalog::from_static)
        .transpose()?
        .flatten();

    let results: Vec<Value> = if jobs == 1 || items.len() == 1 {
        items
            .iter()
            .map(|item| execute_one_item(item, cache.as_ref(), batch_catalog.as_ref()))
            .collect()
    } else {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(jobs.min(items.len()))
            .build()?;
        pool.install(|| {
            items
                .par_iter()
                .map(|item| execute_one_item(item, cache.as_ref(), batch_catalog.as_ref()))
                .collect()
        })
    };

    let completed_count = results
        .iter()
        .filter(|entry| entry["status"] == "completed")
        .count();
    let failed_count = results.len() - completed_count;
    let status = if failed_count == 0 {
        "completed"
    } else {
        "failed"
    };
    println!(
        "{}",
        json!({
            "schemaVersion": 1,
            "status": status,
            "engine": "tiangong-native",
            "engineVersion": env!("CARGO_PKG_VERSION"),
            "profile": local::PROFILE,
            "jobs": jobs,
            "totalCount": results.len(),
            "completedCount": completed_count,
            "failedCount": failed_count,
            "items": results,
        })
    );
    ensure!(failed_count == 0, "local_batch_incomplete");
    Ok(())
}

fn write_run_files(
    output_dir: &Path,
    bytes: &[u8],
    input: &ModelInput,
    prepared: &solver_worker::study::contracts::PreparedInput,
    result: &solver_worker::study::contracts::StudyResult,
) -> anyhow::Result<Value> {
    let summary = json!({
        "schemaVersion": 1, "status": "completed", "engine": "tiangong-native",
        "engineVersion": env!("CARGO_PKG_VERSION"), "profile": local::PROFILE,
        "amount": input.amount, "activityCount": result.x.len(), "inventoryCount": result.g.len(),
        "impactCount": result.h.len(), "coverageGapCount": result.coverage.len(),
        "completeLciaScores": result.complete_lcia_scores, "maxResidual": result.max_residual,
        "elapsedMillis": result.elapsed_millis,
        "files": {"input":"input.json", "prepared":"prepared.json", "result":"result.json"}
    });
    let parent = output_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let staging = tempfile::Builder::new()
        .prefix(".model-calculation-")
        .tempdir_in(parent)?;
    std::fs::write(staging.path().join("input.json"), bytes)?;
    std::fs::write(
        staging.path().join("prepared.json"),
        artifact_bytes(prepared)?,
    )?;
    std::fs::write(
        staging.path().join("result.json"),
        serde_json::to_vec_pretty(result)?,
    )?;
    std::fs::write(
        staging.path().join("summary.json"),
        serde_json::to_vec_pretty(&summary)?,
    )?;
    // Claim an empty target exclusively before publishing files; never replace an existing run.
    let mut directory = std::fs::DirBuilder::new();
    directory.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory.create(output_dir)?;
    for name in ["input.json", "prepared.json", "result.json", "summary.json"] {
        std::fs::rename(staging.path().join(name), output_dir.join(name))?;
    }
    Ok(summary)
}
