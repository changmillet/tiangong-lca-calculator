//! Explicit historical candidate generation. This binary never reads service credentials or publishes.
use clap::Parser;
use std::path::PathBuf;
#[derive(Parser)]
#[command(
    version,
    about = "Generate only an explicitly admitted historical result plan"
)]
struct Args {
    #[arg(long)]
    plan: PathBuf,
    #[arg(long)]
    plan_sha256: String,
    #[arg(long)]
    input_root: PathBuf,
    #[arg(long)]
    output: PathBuf,
    #[arg(long)]
    approved_object_base: String,
    #[arg(long)]
    validate_only: bool,
    /// Local engineering qualification only. Its fingerprint is ineligible for production.
    #[arg(long)]
    offline_verification: bool,
}
fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let Ok(summary) = solver_worker::historical_correction::produce(
        &args.plan,
        &args.plan_sha256,
        &args.input_root,
        &args.output,
        &args.approved_object_base,
        args.validate_only,
        args.offline_verification,
    ) else {
        eprintln!("Historical result generation failed. Retain the private operation evidence.");
        std::process::exit(1);
    };
    println!("{}", serde_json::to_string(&summary)?);
    Ok(())
}
