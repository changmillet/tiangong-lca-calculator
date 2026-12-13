use clap::Parser;
use solver_worker::db_pool::{APP_RESULT_GC, WorkerDbPoolOptions};
use solver_worker::pgbouncer_sqlx::{self as sqlx, Row};
use solver_worker::storage::ObjectStoreClient;
use uuid::Uuid;

#[derive(Debug, Parser)]
#[command(name = "result-gc")]
struct Cli {
    /// `PostgreSQL` URL (preferred env: `DATABASE_URL`, fallback: `CONN`).
    #[arg(long, env = "DATABASE_URL")]
    database_url: Option<String>,
    /// `PostgreSQL` URL fallback used by this project in local `.env`.
    #[arg(long, env = "CONN")]
    conn: Option<String>,
    /// S3-compatible endpoint for result artifacts.
    #[arg(long, env = "S3_ENDPOINT")]
    s3_endpoint: Option<String>,
    /// S3 region.
    #[arg(long, env = "S3_REGION")]
    s3_region: Option<String>,
    /// S3 bucket.
    #[arg(long, env = "S3_BUCKET")]
    s3_bucket: Option<String>,
    /// S3 access key id.
    #[arg(long, env = "S3_ACCESS_KEY_ID")]
    s3_access_key_id: Option<String>,
    /// S3 secret access key.
    #[arg(long, env = "S3_SECRET_ACCESS_KEY")]
    s3_secret_access_key: Option<String>,
    /// Optional S3 session token.
    #[arg(long, env = "S3_SESSION_TOKEN")]
    s3_session_token: Option<String>,
    /// Object key prefix.
    #[arg(long, env = "S3_PREFIX", default_value = "lca-results")]
    s3_prefix: String,
    /// Max rows per GC batch.
    #[arg(long, env = "GC_BATCH_SIZE", default_value_t = 200_i64)]
    batch_size: i64,
    /// Optional hard cap on total processed batches.
    #[arg(long, env = "GC_MAX_BATCHES")]
    max_batches: Option<i64>,
    /// Preview the first batch count without touching storage or deleting rows.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Debug, Clone)]
struct GcCandidate {
    result_id: Uuid,
    artifact_url: String,
    artifact_sha256: Option<String>,
}

#[derive(Debug, Default)]
struct GcTotals {
    total_candidates: u64,
    total_db_deleted: u64,
    total_s3_deleted: u64,
    total_s3_failed: u64,
    batches: i64,
}

const GC_CANDIDATE_QUERY: &str = r"
        WITH ranked AS (
          SELECT
            r.id AS result_id,
            r.artifact_url,
            r.artifact_sha256,
            r.created_at,
            r.expires_at,
            r.is_pinned,
            ROW_NUMBER() OVER (
              PARTITION BY
                w.requested_by,
                r.snapshot_id,
                COALESCE(rc.request_key, w.request_hash, r.job_id::text)
              ORDER BY r.created_at DESC, r.id DESC
            ) AS rn,
            rc.result_id AS active_cache_result_id
          FROM private.lca_results AS r
          LEFT JOIN private.worker_jobs AS w
            ON w.id = r.worker_job_id
          LEFT JOIN private.lca_result_cache AS rc
            ON rc.result_id = r.id
           AND rc.status IN ('pending', 'running', 'ready')
          WHERE r.worker_job_id IS NOT NULL
            -- Recheck the whole request partition, never just the selected row.
            AND ($2::uuid IS NULL OR r.snapshot_id = (
              SELECT snapshot_id FROM private.lca_results WHERE id = $2
            ))
        )
        SELECT result_id, artifact_url, artifact_sha256
        FROM ranked
        WHERE expires_at < now()
          AND is_pinned = false
          AND active_cache_result_id IS NULL
          AND rn > 1
          AND ($2::uuid IS NULL OR result_id = $2)
          AND btrim(artifact_url) <> ''
          AND NOT EXISTS (
            SELECT 1 FROM private.lcia_result_packages AS p
            WHERE p.result_id = ranked.result_id
          )
          AND NOT EXISTS (
            SELECT 1 FROM private.lca_latest_all_unit_results AS u
            WHERE u.result_id = ranked.result_id
          )
          AND NOT EXISTS (
            SELECT 1 FROM private.lca_results AS sibling
            WHERE sibling.artifact_url = ranked.artifact_url
              AND sibling.id <> ranked.result_id
          )
        ORDER BY created_at ASC, result_id
        LIMIT $1
        ";

fn required<'a>(value: Option<&'a str>, name: &str) -> anyhow::Result<&'a str> {
    value.ok_or_else(|| anyhow::anyhow!("missing {name}"))
}

fn resolve_db_url(cli: &Cli) -> anyhow::Result<&str> {
    cli.database_url
        .as_deref()
        .or(cli.conn.as_deref())
        .ok_or_else(|| anyhow::anyhow!("missing DB connection: set DATABASE_URL or CONN"))
}

async fn run_gc(
    pool: &sqlx::PgPool,
    store: &ObjectStoreClient,
    cli: &Cli,
) -> anyhow::Result<GcTotals> {
    run_gc_with(
        cli.batch_size,
        cli.max_batches,
        cli.dry_run,
        |batch_size| fetch_gc_candidates(pool, batch_size),
        |candidate| {
            collect_one(pool, candidate, |url| async move {
                store.delete_object_url(&url).await
            })
        },
    )
    .await
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Removed,
    Protected,
    StorageFailed,
}

async fn run_gc_with<Fetch, FetchFut, Collect, CollectFut>(
    batch_size: i64,
    max_batches: Option<i64>,
    dry_run: bool,
    mut fetch_candidates: Fetch,
    mut collect: Collect,
) -> anyhow::Result<GcTotals>
where
    Fetch: FnMut(i64) -> FetchFut,
    FetchFut: std::future::Future<Output = anyhow::Result<Vec<GcCandidate>>>,
    Collect: FnMut(GcCandidate) -> CollectFut,
    CollectFut: std::future::Future<Output = anyhow::Result<Outcome>>,
{
    let mut totals = GcTotals::default();
    loop {
        if let Some(limit) = max_batches
            && totals.batches >= limit
        {
            break;
        }
        let candidates = fetch_candidates(batch_size).await?;
        if candidates.is_empty() {
            break;
        }
        totals.batches += 1;
        totals.total_candidates += u64::try_from(candidates.len())
            .map_err(|_| anyhow::anyhow!("candidate count overflow"))?;

        if dry_run {
            // A preview has no cursor. Report only counts and never print object locators.
            break;
        }

        let before = totals.total_db_deleted;
        for candidate in candidates {
            let id = candidate.result_id;
            match collect(candidate).await? {
                Outcome::Removed => {
                    totals.total_db_deleted += 1;
                    totals.total_s3_deleted += 1;
                }
                Outcome::StorageFailed => {
                    totals.total_s3_failed += 1;
                    eprintln!(
                        "[warn] result {id} storage outcome unconfirmed, database deletion rolled back"
                    );
                    return Ok(totals);
                }
                Outcome::Protected => {}
            }
        }
        if totals.total_db_deleted == before {
            // Skip a batch with no progress instead of reacquiring the same locks.
            break;
        }
    }
    Ok(totals)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let db_url = resolve_db_url(&cli)?;
    if cli.batch_size <= 0 {
        return Err(anyhow::anyhow!("GC_BATCH_SIZE must be > 0"));
    }

    let endpoint = required(cli.s3_endpoint.as_deref(), "S3_ENDPOINT")?;
    let region = required(cli.s3_region.as_deref(), "S3_REGION")?;
    let bucket = required(cli.s3_bucket.as_deref(), "S3_BUCKET")?;
    let access_key = required(cli.s3_access_key_id.as_deref(), "S3_ACCESS_KEY_ID")?;
    let secret = required(cli.s3_secret_access_key.as_deref(), "S3_SECRET_ACCESS_KEY")?;

    let pool = WorkerDbPoolOptions::new(APP_RESULT_GC)
        .max_connections(4)
        .connect(db_url)
        .await?;
    let store = ObjectStoreClient::new(
        endpoint,
        region,
        bucket,
        &cli.s3_prefix,
        access_key,
        secret,
        cli.s3_session_token.clone(),
    )?;

    let totals = run_gc(&pool, &store, &cli).await?;

    println!(
        "[summary] dry_run={} batches={} candidates={} s3_deleted={} s3_failed={} db_deleted={}",
        cli.dry_run,
        totals.batches,
        totals.total_candidates,
        totals.total_s3_deleted,
        totals.total_s3_failed,
        totals.total_db_deleted
    );
    anyhow::ensure!(
        totals.total_s3_failed == 0,
        "result GC aborted after storage failure, verify the result and object before retrying"
    );
    Ok(())
}

async fn fetch_gc_candidates(
    pool: &sqlx::PgPool,
    batch_size: i64,
) -> anyhow::Result<Vec<GcCandidate>> {
    sqlx::query(GC_CANDIDATE_QUERY)
        .bind(batch_size)
        .bind(Option::<Uuid>::None)
        .fetch_all(pool)
        .await?
        .iter()
        .map(|r| {
            Ok(GcCandidate {
                result_id: r.try_get("result_id")?,
                artifact_url: r.try_get("artifact_url")?,
                artifact_sha256: r.try_get("artifact_sha256")?,
            })
        })
        .collect()
}

/// Serialize with pinning and FK writers, then re-read eligibility on a fresh
/// READ COMMITTED snapshot. Stage the SQL delete before touching storage so
/// even an additional restrictive FK can veto cleanup. Hold one result at a time.
async fn collect_one<F, Fut>(
    pool: &sqlx::PgPool,
    candidate: GcCandidate,
    delete_object: F,
) -> anyhow::Result<Outcome>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    let mut tx = pool.begin().await?;
    let id = candidate.result_id;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL lock_timeout = '2s'")
        .execute(&mut *tx)
        .await?;
    let locked = sqlx::query(
        "SELECT id FROM private.lca_results
         WHERE id = $1 AND artifact_url = $2 AND artifact_sha256 IS NOT DISTINCT FROM $3
         FOR UPDATE SKIP LOCKED",
    )
    .bind(id)
    .bind(&candidate.artifact_url)
    .bind(&candidate.artifact_sha256)
    .fetch_optional(&mut *tx)
    .await?;
    if locked.is_none() {
        tx.rollback().await?;
        return Ok(Outcome::Protected);
    }
    // Even a currently inactive cache entry can become active without changing its FK.
    sqlx::query("SELECT result_id FROM private.lca_result_cache WHERE result_id = $1 FOR UPDATE")
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
    let eligible = sqlx::query(GC_CANDIDATE_QUERY)
        .bind(1_i64)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    if eligible.is_none() {
        tx.rollback().await?;
        return Ok(Outcome::Protected);
    }
    let removed = sqlx::query("DELETE FROM private.lca_results WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    anyhow::ensure!(
        removed.rows_affected() == 1,
        "result GC delete was not applied"
    );
    sqlx::query("SET CONSTRAINTS ALL IMMEDIATE")
        .execute(&mut *tx)
        .await?;

    let deleted = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        delete_object(candidate.artifact_url),
    )
    .await;
    if !matches!(deleted, Ok(Ok(()))) {
        tx.rollback().await?;
        return Ok(Outcome::StorageFailed);
    }
    tx.commit().await.map_err(|_| anyhow::anyhow!(
        "result GC commit outcome unknown after storage removal for result {id}; verify before retry"
    ))?;
    Ok(Outcome::Removed)
}

#[cfg(test)]
mod tests {
    use super::GC_CANDIDATE_QUERY;

    #[test]
    fn candidate_query_uses_db_owned_retention_contract() {
        assert!(
            GC_CANDIDATE_QUERY.contains("r.expires_at"),
            "result_gc must select the DB-owned lca_results.expires_at retention field"
        );
        assert!(
            GC_CANDIDATE_QUERY.contains("r.is_pinned"),
            "result_gc must select the DB-owned lca_results.is_pinned protection field"
        );
        assert!(
            GC_CANDIDATE_QUERY.contains("expires_at < now()"),
            "result_gc candidates must require an expired retention deadline"
        );
        assert!(
            GC_CANDIDATE_QUERY.contains("is_pinned = false"),
            "result_gc candidates must exclude pinned results"
        );
    }

    #[test]
    fn candidate_query_protects_active_and_latest_results() {
        assert!(
            GC_CANDIDATE_QUERY.contains("rc.status IN ('pending', 'running', 'ready')"),
            "result_gc must keep results referenced by active cache rows"
        );
        assert!(
            GC_CANDIDATE_QUERY.contains("active_cache_result_id IS NULL"),
            "result_gc must exclude active cache result ids"
        );
        assert!(
            GC_CANDIDATE_QUERY.contains("ROW_NUMBER() OVER"),
            "result_gc must rank results within each request partition"
        );
        assert!(
            GC_CANDIDATE_QUERY.contains("rn > 1"),
            "result_gc must keep the latest result for a request partition"
        );
    }

    #[test]
    fn candidate_query_uses_worker_jobs_not_legacy_lca_jobs() {
        assert!(
            GC_CANDIDATE_QUERY.contains("private.worker_jobs AS w"),
            "result_gc must group retained results through canonical worker_jobs"
        );
        assert!(
            GC_CANDIDATE_QUERY.contains("w.id = r.worker_job_id"),
            "result_gc must link results through lca_results.worker_job_id"
        );
        assert!(
            !GC_CANDIDATE_QUERY.contains("lca_jobs AS j"),
            "result_gc must not depend on the retired legacy lca_jobs table"
        );
    }

    #[tokio::test]
    async fn dry_run_terminates_after_single_preview_batch_without_max_batches() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use uuid::Uuid;

        use super::{GcCandidate, run_gc_with};

        let fetch_calls = AtomicUsize::new(0);
        let candidates = vec![
            GcCandidate {
                result_id: Uuid::from_u128(1),
                artifact_url: "https://example.invalid/r1".to_owned(),
                artifact_sha256: None,
            },
            GcCandidate {
                result_id: Uuid::from_u128(2),
                artifact_url: "https://example.invalid/r2".to_owned(),
                artifact_sha256: None,
            },
        ];

        let totals = run_gc_with(
            200,
            None,
            true,
            |_| {
                let calls = fetch_calls.fetch_add(1, Ordering::SeqCst) + 1;
                let batch = candidates.clone();
                async move {
                    anyhow::ensure!(calls <= 1, "dry-run must not re-query in an infinite loop");
                    Ok(batch)
                }
            },
            |_| async { panic!("dry-run must not attempt deletion") },
        )
        .await
        .expect("dry-run should terminate cleanly");

        assert_eq!(fetch_calls.load(Ordering::SeqCst), 1);
        assert_eq!(totals.batches, 1);
        assert_eq!(totals.total_candidates, 2);
        assert_eq!(totals.total_s3_deleted, 0);
        assert_eq!(totals.total_db_deleted, 0);
    }

    #[tokio::test]
    async fn partial_failure_requires_inspection_without_retrying_the_batch() {
        use std::cell::Cell;

        let attempts = Cell::new(0);
        let totals = super::run_gc_with(
            3,
            Some(2),
            false,
            |_| async {
                Ok((1..=3)
                    .map(|i| super::GcCandidate {
                        result_id: uuid::Uuid::from_u128(i),
                        artifact_url: String::new(),
                        artifact_sha256: None,
                    })
                    .collect())
            },
            |_| {
                attempts.set(attempts.get() + 1);
                let outcome = if attempts.get() == 1 {
                    super::Outcome::Removed
                } else {
                    super::Outcome::StorageFailed
                };
                async move { Ok(outcome) }
            },
        )
        .await
        .unwrap();
        assert_eq!(attempts.get(), 2);
        assert_eq!(totals.batches, 1);
        assert_eq!(totals.total_s3_failed, 1);
        assert_eq!(totals.total_db_deleted, 1);
    }

    #[tokio::test]
    async fn execute_mode_processes_multiple_batches_until_empty() {
        use std::collections::VecDeque;
        use std::sync::Mutex;
        use uuid::Uuid;

        use super::{GcCandidate, run_gc_with};

        let batches = Mutex::new(VecDeque::from([
            vec![
                GcCandidate {
                    result_id: Uuid::from_u128(10),
                    artifact_url: "https://example.invalid/r10".to_owned(),
                    artifact_sha256: None,
                },
                GcCandidate {
                    result_id: Uuid::from_u128(11),
                    artifact_url: "https://example.invalid/r11".to_owned(),
                    artifact_sha256: None,
                },
            ],
            vec![GcCandidate {
                result_id: Uuid::from_u128(12),
                artifact_url: "https://example.invalid/r12".to_owned(),
                artifact_sha256: None,
            }],
        ]));

        let totals = run_gc_with(
            2,
            None,
            false,
            |_| {
                let next = batches.lock().unwrap().pop_front().unwrap_or_default();
                async move { Ok(next) }
            },
            |_| async { Ok(super::Outcome::Removed) },
        )
        .await
        .expect("execute mode should drain all batches");

        assert_eq!(totals.batches, 2);
        assert_eq!(totals.total_candidates, 3);
        assert_eq!(totals.total_s3_deleted, 3);
        assert_eq!(totals.total_db_deleted, 3);
    }
}

#[cfg(test)]
#[path = "result_gc/database_tests.rs"]
mod database_tests;
