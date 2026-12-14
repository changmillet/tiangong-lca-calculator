//! Explicitly ignored qualification against a dedicated, empty local database.
//! No general deployment URL, password file, inherited PG options or URL logging.
use anyhow::{Result, ensure};
use reqwest::Url;
use solver_worker::pgbouncer_sqlx::{self as sqlx, ConnectOptions, PgPool};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};

const TEST_NAME: &str = "tests::requested_versions_postgres_builder_path";
const CLEAN_CHILD: &str = "_WORKER302_CLEAN_TEST_ENV";
const PG_KEYS: &[&str] = &[
    "PGPASSWORD",
    "PGPASSFILE",
    "PGHOST",
    "PGHOSTADDR",
    "PGPORT",
    "PGUSER",
    "PGDATABASE",
    "PGSSLMODE",
    "PGSSLROOTCERT",
    "PGSSLCERT",
    "PGSSLKEY",
    "PGOPTIONS",
    "PGAPPNAME",
    "PGSERVICE",
    "PGSERVICEFILE",
];

pub(crate) fn validate_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| anyhow::anyhow!("invalid isolated test URL"))?;
    let authority = raw
        .strip_prefix("postgresql://")
        .and_then(|v| v.split('/').next());
    let port = url.port().filter(|p| *p != 0 && *p != 5432);
    let raw_host = authority.and_then(|v| v.rsplit('@').next());
    ensure!(
        url.scheme() == "postgresql"
            && url.host_str() == Some("127.0.0.1")
            && port.is_some()
            && raw_host == port.map(|p| format!("127.0.0.1:{p}")).as_deref()
            && url.path() == "/worker302_isolated"
            && url.query().is_none()
            && url.fragment().is_none()
            && !url.username().is_empty()
            && url.password().is_some_and(|p| !p.is_empty()),
        "isolated test URL is outside the allowed boundary"
    );
    Ok(url)
}

pub(crate) fn delegate_clean_child() -> Result<bool> {
    ensure!(
        std::env::var("WORKER302_TEST_CONFIRM").as_deref() == Ok("isolated"),
        "explicit isolated database confirmation is required"
    );
    if std::env::var(CLEAN_CHILD).as_deref() == Ok("1") {
        // Only test-setting presence is inspected; no inherited value is used or logged.
        ensure!(
            PG_KEYS.iter().all(|key| std::env::var_os(key).is_none()),
            "inherited PostgreSQL settings must be removed from the test process"
        );
        return Ok(false);
    }
    let mut command = std::process::Command::new(std::env::current_exe()?);
    for key in PG_KEYS {
        command.env_remove(key);
    }
    let status = command
        .env(CLEAN_CHILD, "1")
        .args(["--ignored", "--exact", TEST_NAME])
        .status()?;
    ensure!(status.success(), "isolated qualification subprocess failed");
    Ok(true)
}

pub(crate) async fn fixture_pool() -> Result<PgPool> {
    let raw = std::env::var("WORKER302_TEST_URL")
        .map_err(|_| anyhow::anyhow!("dedicated isolated test URL is missing"))?;
    let url = validate_url(&raw)?;
    // An explicit URL password prevents pgpass fallback. The delegated process has no PG* defaults.
    let options: PgConnectOptions = url
        .as_str()
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid isolated connection settings"))?;
    let options = options
        .ssl_mode(PgSslMode::Disable)
        .application_name("worker302-isolated-test")
        .disable_statement_logging();
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .map_err(|_| anyhow::anyhow!("isolated fixture connection failed; details suppressed"))?;
    let (database,limited,owns_schema,empty):(String,bool,bool,bool)=sqlx::query_as(
        "SELECT pg_catalog.current_database(),
          EXISTS(SELECT 1 FROM pg_catalog.pg_roles WHERE rolname=current_user
           AND NOT rolsuper AND NOT rolcreatedb AND NOT rolcreaterole AND NOT rolreplication AND NOT rolbypassrls)
           AND current_user=session_user,
          EXISTS(SELECT 1 FROM pg_catalog.pg_namespace n JOIN pg_catalog.pg_roles r ON r.oid=n.nspowner
           WHERE n.nspname='public' AND r.rolname=current_user),
          NOT EXISTS(SELECT 1 FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
           WHERE n.nspname IN ('public','private','auth','storage') AND c.relkind IN ('r','p','v','m','f'))
           AND pg_catalog.to_regclass('public.processes') IS NULL")
        .fetch_one(&pool).await?;
    ensure!(
        database == "worker302_isolated" && limited && owns_schema && empty,
        "fixture requires the dedicated empty database and its least-privileged schema owner"
    );
    Ok(pool)
}

#[test]
fn test_url_rejects_redirects_defaults_and_non_literal_hosts() {
    assert!(
        validate_url("postgresql://fixture:fixture@127.0.0.1:55432/worker302_isolated").is_ok()
    );
    for value in [
        "postgres://fixture:fixture@127.0.0.1:55432/worker302_isolated",
        "postgresql://fixture:fixture@localhost:55432/worker302_isolated",
        "postgresql://fixture:fixture@2130706433:55432/worker302_isolated",
        "postgresql://fixture:fixture@127.1:55432/worker302_isolated",
        "postgresql://fixture:fixture@127.0.0.1/worker302_isolated",
        "postgresql://fixture:fixture@127.0.0.1:5432/worker302_isolated",
        "postgresql://fixture:fixture@127.0.0.1:55432/postgres",
        "postgresql://fixture:fixture@127.0.0.1:55432/worker302_isolated?host=example.invalid",
        "postgresql://fixture:fixture@127.0.0.1:55432/worker302_isolated#fragment",
        "postgresql://fixture@127.0.0.1:55432/worker302_isolated",
    ] {
        assert!(validate_url(value).is_err());
    }
}
