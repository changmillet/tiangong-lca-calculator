#![allow(clippy::struct_excessive_bools)]

use std::fs;
use std::io::Write;
use std::path::PathBuf;

use clap::Parser;
use solver_worker::readiness::{
    ComputeAnomalyPolicy, MatrixReadinessInput, MatrixReadinessPolicy, verify_matrix_readiness,
};

#[derive(Debug, Parser)]
#[command(name = "matrix-readiness")]
#[command(about = "Verify provider closure, graph readiness, and compute stability.")]
struct Cli {
    #[arg(long)]
    input: PathBuf,
    #[arg(long)]
    out: PathBuf,
    /// Add a digest-bound offline productivity diagnostic without changing the snapshot.
    #[arg(long, value_name="REQUEST_JSON", conflicts_with_all=[
        "allow_equal_fallback","allow_medium_singular_risk","allow_high_singular_risk",
        "no_require_lcia_factors","no_factorization","sample_solve_unit_limit","negative_lcia_policy"
    ])]
    preflight: Option<PathBuf>,
    /// Read just a frozen `ModelSparseData` payload. No coverage or readiness verdict is inferred.
    #[arg(long, requires = "preflight")]
    sparse_only: bool,
    #[arg(long, default_value_t = false)]
    allow_equal_fallback: bool,
    #[arg(long, default_value_t = false)]
    allow_medium_singular_risk: bool,
    #[arg(long, default_value_t = false)]
    allow_high_singular_risk: bool,
    #[arg(long, default_value_t = false)]
    no_require_lcia_factors: bool,
    #[arg(long, default_value_t = false)]
    no_factorization: bool,
    #[arg(long)]
    sample_solve_unit_limit: Option<usize>,
    #[arg(long, value_enum)]
    negative_lcia_policy: Option<CliComputeAnomalyPolicy>,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum CliComputeAnomalyPolicy {
    Ignore,
    Warning,
    Blocker,
}

impl From<CliComputeAnomalyPolicy> for ComputeAnomalyPolicy {
    fn from(value: CliComputeAnomalyPolicy) -> Self {
        match value {
            CliComputeAnomalyPolicy::Ignore => Self::Ignore,
            CliComputeAnomalyPolicy::Warning => Self::Warning,
            CliComputeAnomalyPolicy::Blocker => Self::Blocker,
        }
    }
}

fn publish(path: &std::path::Path, report: &impl serde::Serialize) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    fs::create_dir_all(parent)?;
    let mut output = tempfile::NamedTempFile::new_in(parent)?;
    {
        // A complete graph can contain hundreds of thousands of exchange
        // witnesses. Buffer the small serializer writes before atomic publication.
        let mut buffer = std::io::BufWriter::new(&mut output);
        serde_json::to_writer_pretty(&mut buffer, report)?;
        buffer.write_all(b"\n")?;
        buffer.flush()?;
    }
    output.persist_noclobber(path)?;
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let input_bytes = fs::read(&cli.input)?;
    if let Some(path) = &cli.preflight {
        let request_bytes = fs::read(path)?;
        if cli.sparse_only {
            let report = solver_worker::preflight::inspect_sparse(&input_bytes, &request_bytes)?;
            publish(&cli.out, &report)?;
            println!(
                "[matrix_readiness] productivity={:?} out={}",
                report.productivity_policy_outcome,
                cli.out.display()
            );
            return Ok(());
        }
        let report = solver_worker::preflight::inspect(&input_bytes, &request_bytes)?;
        publish(&cli.out, &report)?;
        println!(
            "[matrix_readiness] status={:?} next_action={} blockers={} findings={} out={}",
            report.readiness.status,
            report.readiness.next_action,
            report.readiness.blockers.len(),
            report.readiness.findings.len(),
            cli.out.display()
        );
        return Ok(());
    }
    let mut input: MatrixReadinessInput = serde_json::from_slice(&input_bytes)?;
    input.policy = merge_policy_overrides(input.policy, &cli);
    let report = verify_matrix_readiness(&input);

    if let Some(parent) = cli.out.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&cli.out, serde_json::to_vec_pretty(&report)?)?;
    println!(
        "[matrix_readiness] status={:?} next_action={} blockers={} findings={} out={}",
        report.status,
        report.next_action,
        report.blockers.len(),
        report.findings.len(),
        cli.out.display()
    );
    Ok(())
}

fn merge_policy_overrides(mut policy: MatrixReadinessPolicy, cli: &Cli) -> MatrixReadinessPolicy {
    if cli.allow_equal_fallback {
        policy.allow_equal_fallback = true;
    }
    if cli.allow_medium_singular_risk {
        policy.allow_medium_singular_risk = true;
    }
    if cli.allow_high_singular_risk {
        policy.allow_high_singular_risk = true;
    }
    if cli.no_require_lcia_factors {
        policy.require_lcia_factors = false;
    }
    if cli.no_factorization {
        policy.run_factorization = false;
    }
    if let Some(limit) = cli.sample_solve_unit_limit {
        policy.sample_solve_unit_limit = limit;
    }
    if let Some(negative_lcia_policy) = cli.negative_lcia_policy {
        policy.negative_lcia_policy = negative_lcia_policy.into();
    }
    policy
}
