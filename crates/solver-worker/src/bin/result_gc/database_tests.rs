//! Synthetic `PostgreSQL` qualification. Never consume a deployment URL.
use super::{GcCandidate, Outcome, Uuid, collect_one, fetch_gc_candidates, sqlx};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};

const SEED: &str = r"
    CREATE SCHEMA private;
    CREATE TABLE private.worker_jobs (
        id uuid PRIMARY KEY, requested_by uuid, request_hash text
    );
    CREATE TABLE private.lca_results (
        id uuid PRIMARY KEY, snapshot_id uuid NOT NULL, job_id uuid,
        worker_job_id uuid REFERENCES private.worker_jobs(id),
        created_at timestamptz NOT NULL, expires_at timestamptz NOT NULL,
        is_pinned boolean NOT NULL, artifact_url text NOT NULL, artifact_sha256 text NOT NULL
    );
    CREATE TABLE private.lca_result_cache (
        result_id uuid REFERENCES private.lca_results(id) ON DELETE SET NULL,
        status text, request_key text
    );
    CREATE TABLE private.lca_latest_all_unit_results (
        result_id uuid REFERENCES private.lca_results(id) ON DELETE CASCADE
    );
    CREATE TABLE private.lcia_result_packages (
        result_id uuid REFERENCES private.lca_results(id) ON DELETE RESTRICT
    );
    INSERT INTO private.worker_jobs
    SELECT lpad(to_hex(i),32,'0')::uuid, '00000000000000000000000000000101'::uuid, 'same-request' FROM generate_series(1, 10) i;
    INSERT INTO private.lca_results
    SELECT id, '00000000000000000000000000000201'::uuid, id, id,
           now() - interval '60 days' + row_number() OVER (ORDER BY id) * interval '1 minute',
           now() - interval '1 day', false, 'https://example.invalid/' || id, repeat('a',64)
      FROM private.worker_jobs;
    INSERT INTO private.lcia_result_packages VALUES ('00000000000000000000000000000001'::uuid);
    INSERT INTO private.lca_latest_all_unit_results VALUES ('00000000000000000000000000000002'::uuid);
    INSERT INTO private.lca_result_cache VALUES ('00000000000000000000000000000003'::uuid, 'ready', 'same-request');
    UPDATE private.lca_results SET is_pinned=true WHERE id='00000000000000000000000000000004'::uuid;
    UPDATE private.lca_results SET expires_at=now()+interval '1 day' WHERE id='00000000000000000000000000000005'::uuid;
    UPDATE private.lca_results SET artifact_url='https://example.invalid/shared'
        WHERE id IN ('00000000000000000000000000000006'::uuid,'00000000000000000000000000000007'::uuid);
    UPDATE private.lca_results SET worker_job_id=NULL WHERE id='00000000000000000000000000000008'::uuid;
";

fn id(i: u128) -> Uuid {
    Uuid::from_u128(i)
}

async fn fixture() -> anyhow::Result<sqlx::PgPool> {
    let socket = std::path::PathBuf::from(std::env::var("WORKER_RESULT_GC_TEST_SOCKET")?);
    anyhow::ensure!(socket.is_absolute());
    let opts = PgConnectOptions::new()
        .socket(socket)
        .port(5432)
        .username("postgres")
        .ssl_mode(PgSslMode::Disable);
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(opts.clone().database("worker_result_gc_test"))
        .await?;
    let name = format!("worker_gc_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await?;
    admin.close().await;
    let pool = PgPoolOptions::new()
        .max_connections(3)
        .connect_with(opts.database(&name))
        .await?;
    sqlx::raw_query(SEED).execute(&pool).await?;
    Ok(pool)
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL 17 test socket"]
async fn preview_protects_retained_rows_before_limiting() -> anyhow::Result<()> {
    let pool = fixture().await?;
    let candidates = fetch_gc_candidates(&pool, 100).await?;
    assert_eq!(
        candidates.iter().map(|v| v.result_id).collect::<Vec<_>>(),
        [id(9)]
    );
    let first = fetch_gc_candidates(&pool, 1).await?;
    assert_eq!(first[0].result_id, id(9));
    Ok(())
}

async fn only_candidate(pool: &sqlx::PgPool) -> anyhow::Result<GcCandidate> {
    let mut rows = fetch_gc_candidates(pool, 10).await?;
    assert_eq!(rows.len(), 1);
    let row = rows.pop().unwrap();
    assert_eq!(row.result_id, id(9));
    Ok(row)
}

async fn unexpected_delete(_: String) -> anyhow::Result<()> {
    panic!("protected object reached storage deletion")
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL 17 test socket"]
async fn rechecks_late_changes_under_lock() -> anyhow::Result<()> {
    let pool = fixture().await?;
    let candidate = only_candidate(&pool).await?;
    for (change, reset) in [
        (
            "INSERT INTO private.lcia_result_packages VALUES ($1)",
            "DELETE FROM private.lcia_result_packages WHERE result_id=$1",
        ),
        (
            "INSERT INTO private.lca_latest_all_unit_results VALUES ($1)",
            "DELETE FROM private.lca_latest_all_unit_results WHERE result_id=$1",
        ),
        (
            "INSERT INTO private.lca_result_cache VALUES ($1,'pending','same-request')",
            "DELETE FROM private.lca_result_cache WHERE result_id=$1",
        ),
        (
            "UPDATE private.lca_results SET is_pinned=true WHERE id=$1",
            "UPDATE private.lca_results SET is_pinned=false WHERE id=$1",
        ),
        (
            "UPDATE private.lca_results SET expires_at=now()+interval '1 day' WHERE id=$1",
            "UPDATE private.lca_results SET expires_at=now()-interval '1 day' WHERE id=$1",
        ),
        (
            "UPDATE private.lca_results SET artifact_url='other' WHERE id=$1",
            "UPDATE private.lca_results SET artifact_url='https://example.invalid/' || id WHERE id=$1",
        ),
        (
            "UPDATE private.lca_results SET artifact_sha256=repeat('b',64) WHERE id=$1",
            "UPDATE private.lca_results SET artifact_sha256=repeat('a',64) WHERE id=$1",
        ),
        (
            "UPDATE private.worker_jobs SET request_hash='unique' WHERE id=$1",
            "UPDATE private.worker_jobs SET request_hash='same-request' WHERE id=$1",
        ),
    ] {
        sqlx::query(change).bind(id(9)).execute(&pool).await?;
        assert_eq!(
            collect_one(&pool, candidate.clone(), unexpected_delete).await?,
            Outcome::Protected
        );
        sqlx::query(reset).bind(id(9)).execute(&pool).await?;
        only_candidate(&pool).await?;
    }
    // A second session attempting to pin or attach the result must win
    // if its lock predates the cleaner.
    let mut writer = pool.begin().await?;
    sqlx::query("INSERT INTO private.lcia_result_packages VALUES ($1)")
        .bind(id(9))
        .execute(&mut *writer)
        .await?;
    assert_eq!(
        collect_one(&pool, candidate, unexpected_delete).await?,
        Outcome::Protected
    );
    writer.commit().await?;
    assert!(fetch_gc_candidates(&pool, 100).await?.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL 17 test socket"]
async fn deferred_database_refusal_precedes_object_deletion() -> anyhow::Result<()> {
    let pool = fixture().await?;
    let candidate = only_candidate(&pool).await?;
    sqlx::query("CREATE TABLE private.extra_guard (result_id uuid REFERENCES private.lca_results(id) DEFERRABLE INITIALLY DEFERRED)")
        .execute(&pool).await?;
    sqlx::query("INSERT INTO private.extra_guard VALUES ($1)")
        .bind(id(9))
        .execute(&pool)
        .await?;
    let error = collect_one(&pool, candidate, unexpected_delete)
        .await
        .unwrap_err();
    let cause = error
        .downcast_ref::<sqlx::Error>()
        .unwrap()
        .as_database_error()
        .unwrap();
    assert!(cause.is_foreign_key_violation());
    only_candidate(&pool).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL 17 test socket"]
async fn roll_back_storage_failure_and_skip_a_competing_cleaner() -> anyhow::Result<()> {
    let pool = fixture().await?;
    let candidate = only_candidate(&pool).await?;
    let failed = collect_one(&pool, candidate.clone(), |_| async {
        anyhow::bail!("synthetic storage failure")
    })
    .await?;
    assert_eq!(failed, Outcome::StorageFailed);
    let retry = only_candidate(&pool).await?;
    let peer = &pool;
    let racing = candidate.clone();
    let removed = collect_one(&pool, retry, |url| async move {
        assert_eq!(url, racing.artifact_url);
        assert_eq!(
            collect_one(peer, racing, unexpected_delete).await?,
            Outcome::Protected
        );
        Ok(())
    })
    .await?;
    assert_eq!(removed, Outcome::Removed);
    assert_eq!(
        collect_one(&pool, candidate, unexpected_delete).await?,
        Outcome::Protected
    );
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM private.lca_results ORDER BY id")
        .fetch_all(&pool)
        .await?;
    assert_eq!(
        ids,
        (1..=10).filter(|i| *i != 9).map(id).collect::<Vec<_>>()
    );
    Ok(())
}
