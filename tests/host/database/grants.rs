use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;

use futures::{StreamExt, TryStreamExt, stream};
use secrecy::SecretString;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use tokio::time::{sleep, timeout};
use zirbana::errors::Subject;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::record::Instance;
use zirbana_docker::DockerError;
use zirbana_placement::catalog::Generated;
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::changes::HazardKind;

use super::server::{login, sqlstate};
use crate::support::services::{LocalServices, credential, deployment_failure, endpoints, shared};

// --- [VALUES] --------------------------------------------------------------------------

const PORTFOLIO: &str = "portfolio_db";
const SHOP: &str = "shop_db";
const BLOG: &str = "blog_db";

// --- [FIXTURES] ------------------------------------------------------------------------

fn password<'record>(held: &'record Instance, role: &str) -> io::Result<&'record SecretString> { credential(held, role, Generated::Password) }

fn portfolio(allow: &[&str]) -> Value {
    json!({"db": {"postgres": {
        "extensions": ["vector"],
        "settings": {"statement_timeout": "137ms", "idle_in_transaction_session_timeout": "9s"},
        "structure": {"folder": "sql", "allow": allow},
    }}})
}

fn shop() -> Value { json!({"db": {"postgres": {}}}) }

async fn current(connection: &mut PgConnection) -> Result<(String, String, String), sqlx::Error> {
    sqlx::query_as("SELECT current_user::text, current_database()::text, current_setting('statement_timeout')").fetch_one(connection).await
}

async fn ended(admin: &mut PgConnection, pid: i32) -> Result<(), Box<dyn Error>> {
    timeout(Duration::from_secs(5), async {
        while sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE pid = $1)").bind(pid).fetch_one(&mut *admin).await? {
            sleep(Duration::from_millis(25)).await;
        }
        Ok::<(), sqlx::Error>(())
    })
    .await??;
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn shared_postgres_preserves_data_and_repairs_only_the_affected_share() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-grants").await?;
    let sql = case.host.root.join("portfolio/sql");
    fs_err::create_dir_all(&sql)?;
    fs_err::write(sql.join("note.sql"), "CREATE TABLE note (body text NOT NULL);")?;
    fs_err::write(sql.join("item.sql"), "CREATE TABLE item (id bigserial PRIMARY KEY, name text); CREATE FUNCTION answer() RETURNS int LANGUAGE sql AS 'SELECT 42';")?;
    fs_err::write(sql.join("README.md"), "not a SQL declaration")?;
    let both = async |allow: &[&str]| case.apply(json!({"portfolio": portfolio(allow), "shop": shop()}), shared(ResourceKind::Postgres, &[])).await;
    both(&[]).await?;
    let held = case.stored(ServiceKind::Resource(ResourceKind::Postgres)).await?;
    let address = endpoints(&held)?;
    let pooler = address.pooler.ok_or("no pooler port")?;
    let secret = password(&held, PORTFOLIO)?;

    let mut admin = login(address.server, "postgres", address.password, "postgres").await?;
    let basis = "SELECT datname::text, oid::text, pg_get_userbyid(datdba)::text FROM pg_database WHERE datname IN ('portfolio_db','shop_db') ORDER BY datname";
    let databases = sqlx::query_as::<_, (String, String, String)>(basis).fetch_all(&mut admin).await?;
    assert_matches!(databases.as_slice(), [(portfolio, _, owner), (shop, _, shop_owner)] if portfolio == PORTFOLIO && owner == "portfolio_db_owner" && shop == SHOP && shop_owner == SHOP);
    let roles = "SELECT rolname::text, oid::text, rolpassword FROM pg_authid WHERE rolname IN ('portfolio_db','portfolio_db_read','portfolio_db_owner','shop_db','shop_db_read') ORDER BY rolname";
    let authority = sqlx::query_as::<_, (String, String, String)>(roles).fetch_all(&mut admin).await?;
    assert_eq!(authority.len(), 5);
    both(&[]).await?;
    assert_eq!(sqlx::query_as::<_, (String, String, String)>(roles).fetch_all(&mut admin).await?, authority, "a second apply leaves each role and password as they were");

    let mut runtime = login(pooler, PORTFOLIO, secret, PORTFOLIO).await?;
    assert_eq!(current(&mut runtime).await?, (PORTFOLIO.to_owned(), PORTFOLIO.to_owned(), "137ms".to_owned()));
    let bounds = "SELECT current_setting('idle_in_transaction_session_timeout'), current_setting('temp_file_limit')";
    let runtime_bounds = sqlx::query_as::<_, (String, String)>(bounds).fetch_one(&mut runtime).await?;
    assert_eq!(runtime_bounds.0, "9s");
    assert_ne!(runtime_bounds.1, "-1");
    let mut transaction = runtime.begin().await?;
    sqlx::query("INSERT INTO note VALUES ('kept')").execute(&mut *transaction).await?;
    let item = sqlx::query_scalar::<_, i64>("INSERT INTO item (name) VALUES ('mine') RETURNING id").fetch_one(&mut *transaction).await?;
    let extension = sqlx::query_scalar::<_, f64>("SELECT '[1,2]'::vector <-> '[4,6]'::vector").fetch_one(&mut *transaction).await?;
    let answer = sqlx::query_scalar::<_, i32>("SELECT answer()").fetch_one(&mut *transaction).await?;
    transaction.commit().await?;
    let create = sqlstate(sqlx::query("CREATE TABLE mine (x int)").execute(&mut runtime).await)?;
    assert_eq!((item, extension, answer, create.as_deref()), (1, 5.0, 42, Some("42501")));
    runtime.close().await?;

    let mut drifted = login(address.server, "postgres", address.password, PORTFOLIO).await?;
    sqlx::raw_sql(
        "GRANT UPDATE ON note TO portfolio_db_read; GRANT EXECUTE ON FUNCTION answer() TO PUBLIC; GRANT CREATE ON SCHEMA public TO portfolio_db; REVOKE SELECT ON note FROM portfolio_db_read",
    )
    .execute(&mut drifted)
    .await?;
    drifted.close().await?;
    both(&[]).await?;
    let mut reader = login(address.server, "portfolio_db_read", password(&held, "portfolio_db_read")?, PORTFOLIO).await?;
    assert_eq!(sqlx::query_as::<_, (String, String)>(bounds).fetch_one(&mut reader).await?, runtime_bounds);
    let default = sqlx::query_scalar::<_, String>("SHOW default_transaction_read_only").fetch_one(&mut reader).await?;
    let body = sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_one(&mut reader).await?;
    let protected = sqlstate(sqlx::query("UPDATE note SET body = 'changed'").execute(&mut reader).await)?;
    sqlx::query("SET default_transaction_read_only = off").execute(&mut reader).await?;
    let update = sqlstate(sqlx::query("UPDATE note SET body = 'changed'").execute(&mut reader).await)?;
    let execute = sqlstate(sqlx::query("SELECT answer()").execute(&mut reader).await)?;
    let role = sqlstate(sqlx::query("SET ROLE portfolio_db").execute(&mut reader).await)?;
    reader.close().await?;
    assert_eq!(
        (default.as_str(), body.as_str(), protected.as_deref(), update.as_deref(), execute.as_deref(), role.as_deref()),
        ("on", "kept", Some("25006"), Some("42501"), Some("42501"), Some("42501"))
    );

    let key = password(&held, SHOP)?;
    let foreign = sqlstate(login(address.server, SHOP, key, PORTFOLIO).await)?;
    let mut own = login(pooler, SHOP, key, SHOP).await?;
    assert_eq!(sqlx::query_as::<_, (String, String)>(bounds).fetch_one(&mut own).await?.0, "1min", "a database that states no limit keeps the server's");
    sqlx::query("CREATE TABLE sale (amount int);").execute(&mut own).await?;
    sqlx::query("INSERT INTO sale VALUES (19)").execute(&mut own).await?;
    own.close().await?;
    assert_eq!(foreign.as_deref(), Some("42501"));

    let limit = sqlx::query_scalar::<_, i32>("SELECT rolconnlimit FROM pg_roles WHERE rolname = 'shop_db'").fetch_one(&mut admin).await?;
    let direct = 2;
    assert!(limit > direct, "the role needs simultaneous direct and pooled sessions");
    let open = async |port: NonZero<u16>, statement: &'static str| {
        let mut client = login(port, SHOP, key, SHOP).await?;
        sqlx::query(statement).execute(&mut client).await?;
        let pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&mut client).await?;
        Ok::<_, sqlx::Error>((client, pid))
    };
    let mut sessions = timeout(Duration::from_secs(20), stream::iter(0..limit - direct).then(async |_| open(pooler, "BEGIN").await).try_collect::<Vec<_>>()).await??;
    sessions.extend(stream::iter(0..direct).then(async |_| open(address.server, "SELECT 1").await).try_collect::<Vec<_>>().await?);
    let past = sqlstate(login(address.server, SHOP, key, SHOP).await)?;
    let watched = "SELECT pid FROM pg_stat_activity WHERE usename = 'shop_db'";
    let active = sqlx::query_scalar::<_, i32>(watched).fetch_all(&mut admin).await?.into_iter().collect::<BTreeSet<_>>();
    assert_eq!((active, past.as_deref()), (sessions.iter().map(|(_, pid)| *pid).collect(), Some("53300")));
    let (closed, closed_pid) = sessions.pop().ok_or("no direct connection to release")?;
    closed.close().await?;
    ended(&mut admin, closed_pid).await?;
    let mut replacement = login(address.server, SHOP, key, SHOP).await?;
    assert_eq!(sqlx::query_scalar::<_, i32>("SELECT amount FROM sale").fetch_one(&mut replacement).await?, 19);
    stream::iter(sessions.into_iter().map(|(client, _)| client).chain([replacement])).then(async |session| session.close().await).try_collect::<()>().await?;

    let mut previous = login(address.server, PORTFOLIO, secret, PORTFOLIO).await?;
    let previous_pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&mut previous).await?;
    case.apply(json!({"shop": shop()}), shared(ResourceKind::Postgres, &[])).await?;
    let retired_pool = sqlstate(login(pooler, PORTFOLIO, secret, PORTFOLIO).await)?;
    let retired_direct = sqlstate(login(address.server, PORTFOLIO, secret, PORTFOLIO).await)?;
    assert_eq!((retired_pool.as_deref(), retired_direct.as_deref()), (Some("08P01"), Some("28P01")));
    ended(&mut admin, previous_pid).await?;
    assert_eq!(sqlx::query_as::<_, (String, String, String)>(basis).fetch_all(&mut admin).await?, databases);
    both(&[]).await?;
    let mut returned = login(pooler, PORTFOLIO, secret, PORTFOLIO).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_one(&mut returned).await?, "kept");
    returned.close().await?;
    sqlx::query("ALTER ROLE portfolio_db PASSWORD 'different from the recorded credential'").execute(&mut admin).await?;
    assert_eq!(sqlstate(login(address.server, PORTFOLIO, secret, PORTFOLIO).await)?.as_deref(), Some("28P01"));
    both(&[]).await?;
    login(address.server, PORTFOLIO, secret, PORTFOLIO).await?.close().await?;

    let [note, source] = ["note.sql", "source.sql"].map(|file| sql.join(file));
    fs_err::write(&note, "CREATE TABLE note (body text NOT NULL, source text DEFAULT 'web');")?;
    fs_err::write(&source, "CREATE INDEX note_body ON note (body); CREATE SCHEMA archive; CREATE VIEW archive.notes AS SELECT body, source FROM public.note;")?;
    both(&[]).await?;
    let mut schema = login(address.server, "postgres", address.password, PORTFOLIO).await?;
    sqlx::query("DROP INDEX note_body").execute(&mut schema).await?;
    both(&[]).await?;
    let saved = "SELECT body, source, to_regclass('note_body') IS NOT NULL FROM archive.notes";
    let data = ("kept".to_owned(), "web".to_owned(), true);
    assert_eq!(sqlx::query_as::<_, (String, String, bool)>(saved).fetch_one(&mut schema).await?, data, "a dropped index returns");
    fs_err::write(&note, "CREATE TABLE note (body text NOT NULL);")?;
    fs_err::remove_file(&source)?;
    let declined = deployment_failure(both(&[]).await);
    assert_matches!(
        declined,
        Some(DeploymentError::At { subject: Subject::Declared(owner), source: deref!(DeploymentError::Postgres(PostgresError::Hazards { database, hazards })) })
            if owner.to_string() == "app:portfolio/database:db" && database == PORTFOLIO && [HazardKind::DropColumn, HazardKind::DropSchema].iter().all(|kind| hazards.iter().any(|hazard| hazard.kind == *kind))
    );
    assert_eq!(sqlx::query_as::<_, (String, String, bool)>(saved).fetch_one(&mut schema).await?, data);
    both(&["drop-column", "drop-schema"]).await?;
    let reverted = sqlx::query_as::<_, (String, bool)>("SELECT body, to_regnamespace('archive') IS NULL FROM note").fetch_one(&mut schema).await?;
    assert_eq!(reverted, ("kept".to_owned(), true));
    assert_eq!(sqlx::query_as::<_, (String, String, String)>(basis).fetch_all(&mut admin).await?, databases);
    schema.close().await?;
    admin.close().await?;
    Ok(())
}

#[tokio::test]
async fn a_failed_declaration_leaves_no_tables_and_the_same_database_accepts_the_repaired_structure() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-folder").await?;
    let sql = case.host.root.join("blog/sql");
    fs_err::create_dir_all(&sql)?;
    fs_err::write(sql.join("half.sql"), "CREATE TABLE half (x int);")?;
    fs_err::write(sql.join("wrong.sql"), "CREATE TABLE unresolvable (x nonexistent_type);")?;
    let blog = async || case.apply(json!({"blog": {"db": {"postgres": {"extensions": ["postgis"], "structure": {"folder": "sql"}}}}}), shared(ResourceKind::Postgres, &[])).await;
    let failed = deployment_failure(blog().await);
    assert_matches!(
        failed,
        Some(DeploymentError::At { subject: Subject::Declared(owner), source: deref!(DeploymentError::Postgres(PostgresError::Docker(deref!(DockerError::Exited { command, status: 3, stderr, .. })))) })
            if owner.to_string() == "app:blog/database:db" && command == "psql" && stderr.contains("type \"nonexistent_type\" does not exist")
    );
    let held = case.stored(ServiceKind::Resource(ResourceKind::Postgres)).await?;
    let address = endpoints(&held)?;
    let mut before = login(address.server, "postgres", address.password, BLOG).await?;
    let catalog = "SELECT oid::text, to_regclass('half') IS NOT NULL, to_regclass('unresolvable') IS NOT NULL FROM pg_database WHERE datname = current_database()";
    let (identity, first_table, second_table) = sqlx::query_as::<_, (String, bool, bool)>(catalog).fetch_one(&mut before).await?;
    assert_eq!((first_table, second_table), (false, false));
    before.close().await?;
    fs_err::remove_file(sql.join("wrong.sql"))?;
    blog().await?;
    let mut runtime = login(address.pooler.ok_or("no pooler port")?, BLOG, password(&held, BLOG)?, BLOG).await?;
    assert_eq!(sqlx::query_as::<_, (String, bool, bool)>(catalog).fetch_one(&mut runtime).await?, (identity, true, false));
    assert_eq!(sqlx::query_scalar::<_, i32>("INSERT INTO half VALUES (31) RETURNING x").fetch_one(&mut runtime).await?, 31);
    runtime.close().await?;
    Ok(())
}
