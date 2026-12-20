use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::{env, io};

use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::NEVec;
use serde_json::json;
use sqlx::{Connection, PgConnection};
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use zirbana_deployment::DriverError;
use zirbana_deployment::shares::{self, SharePlan, ShareRequests};
use zirbana_docker::DockerError;
use zirbana_docker::project::project;
use zirbana_document::catalog::postgres::{Extension, SchemaRisk, Setting};
use zirbana_document::error::Subject;
use zirbana_document::identity::Owner;
use zirbana_document::names::Name;
use zirbana_document::secret::Generated;
use zirbana_shares::error::ShareFailure;
use zirbana_shares::postgres::structure::{Declaration, Structure, read};
use zirbana_shares::postgres::{Change, Desired, Plan, Target};
use zirbana_state::record::{CredentialKind, Instance};

use super::server::{Started, begun, login, sqlstate};
use crate::support::endpoint::{docker_host, local_docker};

const PORTFOLIO: &str = "portfolio_db";
const SHOP: &str = "shop_db";
const BLOG: &str = "blog_db";
const CHILD_RECORD: &str = "ZIRBANA_DATABASE_TEST_RECORD";

#[derive(Clone)]
struct Share {
    owner: Owner,
    spelling: &'static str,
    extensions: BTreeSet<Extension>,
    settings: BTreeMap<String, Setting>,
    folder: Option<BTreeMap<PathBuf, Vec<u8>>>,
    allow: BTreeSet<SchemaRisk>,
    replicas: usize,
}

impl Share {
    fn new(app: &str, spelling: &'static str) -> Result<Self, zirbana_document::error::Refusal> {
        Ok(Self {
            owner: Owner::App { app: format!("app:{app}").parse()?, key: "db".parse()? },
            spelling,
            extensions: BTreeSet::new(),
            settings: BTreeMap::new(),
            folder: None,
            allow: BTreeSet::new(),
            replicas: 1,
        })
    }

    fn desired(&self) -> Desired<'_> {
        Desired {
            owner: &self.owner,
            spelling: self.spelling,
            extensions: &self.extensions,
            settings: &self.settings,
            folder: self.folder.as_ref().map(|files| Declaration { files, allow: &self.allow }),
            replicas: self.replicas,
            work: &[],
            transfers: 0,
            sender_replicas: const { &BTreeMap::new() },
        }
    }
}

async fn proposal(case: &Started, shares: &[&Share]) -> Result<SharePlan, NEVec<DriverError>> {
    let requests = ShareRequests::Postgres(shares.iter().map(|share| share.desired()).collect());
    shares::plan(requests, &case.docker, &case.project, &case.instance, &case.held, NonZero::<usize>::MIN).await
}

fn changes(plan: &SharePlan) -> &Plan {
    let SharePlan::Databases(changes) = plan else { panic!("expected a PostgreSQL plan, received {plan:?}") };
    changes
}

async fn reconcile(case: &Started, plan: &SharePlan) -> Result<BTreeSet<String>, io::Error> {
    shares::apply(&case.docker, &case.project, &case.instance, &case.held, plan).await.map_err(|errors| io::Error::other(format!("{errors:?}")))
}

fn drivers(errors: NEVec<DriverError>) -> io::Error { io::Error::other(format!("{errors:?}")) }

async fn current(connection: &mut PgConnection) -> Result<(String, String, String), sqlx::Error> {
    sqlx::query_as("SELECT current_user::text, current_database()::text, current_setting('statement_timeout')").fetch_one(connection).await
}

#[tokio::test]
async fn shared_postgres_preserves_data_and_repairs_only_the_affected_share() -> Result<(), Box<dyn Error>> {
    let sql = tempfile::tempdir()?;
    fs_err::tokio::write(sql.path().join("note.sql"), "CREATE TABLE note (body text NOT NULL);").await?;
    fs_err::tokio::write(sql.path().join("item.sql"), "CREATE TABLE item (id bigserial PRIMARY KEY, name text); CREATE FUNCTION answer() RETURNS int LANGUAGE sql AS 'SELECT 42';").await?;
    fs_err::tokio::write(sql.path().join("README.md"), "not a SQL declaration").await?;
    let portfolio = Share {
        extensions: BTreeSet::from([Extension::from("vector")]),
        folder: Some(read(sql.path()).await?),
        settings: BTreeMap::from([("statement_timeout".to_owned(), Setting::Text("137ms".to_owned()))]),
        replicas: 2,
        ..Share::new("portfolio", PORTFOLIO)?
    };
    let shop = Share { replicas: 2, ..Share::new("shop", SHOP)? };
    let case = begun(
        "host-grants",
        [&portfolio, &shop].map(|share| (share.spelling, &share.extensions)),
        [("portfolio_db", CredentialKind::Migrated), ("portfolio_db_read", CredentialKind::Login), ("shop_db", CredentialKind::Login), ("shop_db_read", CredentialKind::Login)]
            .map(|(role, kind)| (role.to_owned(), kind))
            .into(),
    )
    .await?;
    let address = case.address()?;
    let first = proposal(&case, &[&portfolio, &shop]).await.map_err(drivers)?;
    assert_matches!(
        changes(&first).steps.iter().find(|step| matches!(step, Change::Apply { database, .. } if database == PORTFOLIO)),
        Some(Change::Apply { structure: Structure::Declared { files, allow }, .. })
            if files.iter().map(|(path, _)| path.as_path()).eq(["item.sql", "note.sql"].map(std::path::Path::new)) && allow.is_empty()
    );
    assert_eq!(reconcile(&case, &first).await?, [PORTFOLIO.to_owned(), SHOP.to_owned()].into());

    let mut admin = login(address.server, "postgres", address.password, "postgres").await?;
    let basis = "SELECT datname::text, oid::text, pg_get_userbyid(datdba)::text FROM pg_database WHERE datname IN ('portfolio_db','shop_db') ORDER BY datname";
    let databases = sqlx::query_as::<_, (String, String, String)>(basis).fetch_all(&mut admin).await?;
    assert_matches!(&databases[..], [(portfolio, _, owner), (shop, _, shop_owner)] if portfolio == PORTFOLIO && owner == "portfolio_db_owner" && shop == SHOP && shop_owner == SHOP);
    let roles = "SELECT rolname::text, oid::text, rolpassword FROM pg_authid WHERE rolname IN ('portfolio_db','portfolio_db_read','portfolio_db_owner','shop_db','shop_db_read') ORDER BY rolname";
    let authority = sqlx::query_as::<_, (String, String, String)>(roles).fetch_all(&mut admin).await?;
    assert_eq!(authority.len(), 5);
    let still = proposal(&case, &[&portfolio, &shop]).await.map_err(drivers)?;
    assert_eq!(changes(&still), &Plan::default());
    assert!(reconcile(&case, &still).await?.is_empty());
    assert_eq!(sqlx::query_as::<_, (String, String, String)>(roles).fetch_all(&mut admin).await?, authority);

    let mut runtime = login(address.pooler, PORTFOLIO, case.credential(PORTFOLIO)?, PORTFOLIO).await?;
    assert_eq!(current(&mut runtime).await?, (PORTFOLIO.to_owned(), PORTFOLIO.to_owned(), "137ms".to_owned()));
    let bounds = "SELECT current_setting('idle_in_transaction_session_timeout'), current_setting('temp_file_limit')";
    let runtime_bounds = sqlx::query_as::<_, (String, String)>(bounds).fetch_one(&mut runtime).await?;
    assert_eq!(runtime_bounds.0, "1min");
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
    let grants = proposal(&case, &[&portfolio, &shop]).await.map_err(drivers)?;
    assert_matches!(&changes(&grants).steps[..], [Change::Grant { database, structured: true }, ..] if database == PORTFOLIO);
    assert!(changes(&grants).steps.iter().all(|step| step.target() == Target::Database(PORTFOLIO)), "{grants:?}");
    assert!(reconcile(&case, &grants).await?.is_empty());

    let mut reader = login(address.server, "portfolio_db_read", case.credential("portfolio_db_read")?, PORTFOLIO).await?;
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
    let key = case.credential(SHOP)?;
    let foreign = sqlstate(login(address.server, SHOP, key, PORTFOLIO).await)?;
    let mut own = login(address.pooler, SHOP, key, SHOP).await?;
    sqlx::query("CREATE TABLE sale (amount int);").execute(&mut own).await?;
    sqlx::query("INSERT INTO sale VALUES (19)").execute(&mut own).await?;
    own.close().await?;
    assert_eq!(foreign.as_deref(), Some("42501"));

    let limit = sqlx::query_scalar::<_, i32>("SELECT rolconnlimit FROM pg_roles WHERE rolname = 'shop_db'").fetch_one(&mut admin).await?;
    let direct = i32::try_from(shop.replicas)? + 1;
    assert!(limit > direct, "the role needs simultaneous direct and pooled sessions");
    let backend_pid = "SELECT pg_backend_pid()";
    let (pooled, backends): (Vec<_>, BTreeSet<_>) = timeout(
        Duration::from_secs(20),
        stream::iter(0..limit - direct)
            .then(async |_| {
                let mut client = login(address.pooler, SHOP, key, SHOP).await?;
                sqlx::query("BEGIN").execute(&mut client).await?;
                let pid = sqlx::query_scalar::<_, i32>(backend_pid).fetch_one(&mut client).await?;
                Ok::<_, sqlx::Error>((client, pid))
            })
            .try_collect::<Vec<_>>(),
    )
    .await??
    .into_iter()
    .unzip();
    let mut opened = stream::iter(0..direct)
        .then(async |_| {
            let mut client = login(address.server, SHOP, key, SHOP).await?;
            let pid = sqlx::query_scalar::<_, i32>(backend_pid).fetch_one(&mut client).await?;
            Ok::<_, sqlx::Error>((client, pid))
        })
        .try_collect::<Vec<_>>()
        .await?;
    let past = sqlstate(login(address.server, SHOP, key, SHOP).await)?;
    let watched = "SELECT pid FROM pg_stat_activity WHERE usename = 'shop_db'";
    let active = sqlx::query_scalar::<_, i32>(watched).fetch_all(&mut admin).await?.into_iter().collect::<BTreeSet<_>>();
    let held = backends.iter().copied().chain(opened.iter().map(|(_, pid)| *pid)).collect::<BTreeSet<_>>();
    assert_eq!((active.len(), active, past.as_deref()), (usize::try_from(limit)?, held, Some("53300")));
    let (closed, pid) = opened.pop().ok_or_else(|| io::Error::other("no direct connection to release"))?;
    closed.close().await?;
    let live = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE pid = $1)";
    timeout(Duration::from_secs(5), async {
        while sqlx::query_scalar::<_, bool>(live).bind(pid).fetch_one(&mut admin).await? {
            sleep(Duration::from_millis(25)).await;
        }
        Ok::<(), sqlx::Error>(())
    })
    .await??;
    let mut replacement = login(address.server, SHOP, key, SHOP).await?;
    assert_eq!(sqlx::query_scalar::<_, i32>("SELECT amount FROM sale").fetch_one(&mut replacement).await?, 19);
    stream::iter(pooled.into_iter().chain(opened.into_iter().map(|(client, _)| client)).chain([replacement])).then(async |session| session.close().await).try_collect::<()>().await?;

    let mut previous = login(address.server, PORTFOLIO, case.credential(PORTFOLIO)?, PORTFOLIO).await?;
    let previous_pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&mut previous).await?;
    assert!(sqlx::query_scalar::<_, bool>(live).bind(previous_pid).fetch_one(&mut admin).await?);
    let retire = proposal(&case, &[&shop]).await.map_err(drivers)?;
    assert_eq!(
        changes(&retire)
            .steps
            .iter()
            .filter_map(|step| match step {
                Change::Retire { role } => Some(role.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>(),
        ["portfolio_db", "portfolio_db_owner", "portfolio_db_read"]
    );
    assert!(reconcile(&case, &retire).await?.is_empty());
    let password = case.credential(PORTFOLIO)?;
    let retired_pool = sqlstate(login(address.pooler, PORTFOLIO, password, PORTFOLIO).await)?;
    let retired_direct = sqlstate(login(address.server, PORTFOLIO, password, PORTFOLIO).await)?;
    assert_eq!((retired_pool.as_deref(), retired_direct.as_deref()), (Some("08P01"), Some("28000")));
    timeout(Duration::from_secs(5), async {
        while sqlx::query_scalar::<_, bool>(live).bind(previous_pid).fetch_one(&mut admin).await? {
            sleep(Duration::from_millis(25)).await;
        }
        Ok::<(), sqlx::Error>(())
    })
    .await??;
    assert_eq!(sqlx::query_as::<_, (String, String, String)>(basis).fetch_all(&mut admin).await?, databases);
    let back = proposal(&case, &[&portfolio, &shop]).await.map_err(drivers)?;
    assert_eq!(
        changes(&back)
            .steps
            .iter()
            .filter_map(|step| match step {
                Change::EnableLogin { role } => Some(role.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>(),
        ["portfolio_db", "portfolio_db_owner", "portfolio_db_read"]
    );
    assert!(reconcile(&case, &back).await?.is_empty());
    let mut runtime = login(address.pooler, PORTFOLIO, case.credential(PORTFOLIO)?, PORTFOLIO).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_one(&mut runtime).await?, "kept");
    let mut own = login(address.server, SHOP, key, SHOP).await?;
    assert_eq!(sqlx::query_scalar::<_, i32>("SELECT amount FROM sale").fetch_one(&mut own).await?, 19);
    own.close().await?;
    runtime.close().await?;
    sqlx::query("ALTER ROLE portfolio_db PASSWORD 'different from the recorded credential'").execute(&mut admin).await?;
    assert_eq!(sqlstate(login(address.server, PORTFOLIO, case.credential(PORTFOLIO)?, PORTFOLIO).await)?.as_deref(), Some("28P01"));
    let credentials = proposal(&case, &[&portfolio, &shop]).await.map_err(drivers)?;
    assert_matches!(&changes(&credentials).steps[..], [Change::ResetPassword { role }] if role == PORTFOLIO);
    assert!(reconcile(&case, &credentials).await?.is_empty());
    login(address.server, PORTFOLIO, case.credential(PORTFOLIO)?, PORTFOLIO).await?.close().await?;

    fs_err::tokio::write(sql.path().join("note.sql"), "CREATE TABLE note (body text NOT NULL, source text DEFAULT 'web');").await?;
    fs_err::tokio::write(sql.path().join("source.sql"), "CREATE INDEX note_body ON note (body); CREATE SCHEMA archive; CREATE VIEW archive.notes AS SELECT body, source FROM public.note;").await?;
    let expanded = Share { folder: Some(read(sql.path()).await?), ..portfolio.clone() };
    let additive = proposal(&case, &[&expanded, &shop]).await.map_err(drivers)?;
    assert!(reconcile(&case, &additive).await?.is_empty());
    let current = proposal(&case, &[&expanded, &shop]).await.map_err(drivers)?;
    assert_eq!(changes(&current), &Plan::default());
    let mut schema = login(address.server, "postgres", address.password, PORTFOLIO).await?;
    sqlx::query("DROP INDEX note_body").execute(&mut schema).await?;
    let repair = proposal(&case, &[&expanded, &shop]).await.map_err(drivers)?;
    assert_matches!(&changes(&repair).steps[..], [Change::Apply { database, structure: Structure::Planned(plans), .. }] if database == PORTFOLIO && !plans.is_empty());
    assert!(reconcile(&case, &repair).await?.is_empty());
    let saved = "SELECT body, source, to_regclass('note_body') IS NOT NULL FROM archive.notes";
    let data = ("kept".to_owned(), "web".to_owned(), true);
    assert_eq!(sqlx::query_as::<_, (String, String, bool)>(saved).fetch_one(&mut schema).await?, data);
    let declined = proposal(&case, &[&portfolio, &shop]).await;
    assert_matches!(
        declined.as_ref().err().map(NEVec::split_first),
        Some((DriverError::Shares(ShareFailure::SchemaHazards { database, hazards }), []))
            if database == PORTFOLIO && hazards.iter().any(|hazard| hazard.kind == SchemaRisk::DropColumn) && hazards.iter().any(|hazard| hazard.kind == SchemaRisk::DropSchema)
    );
    assert_eq!(sqlx::query_as::<_, (String, String, bool)>(saved).fetch_one(&mut schema).await?, data);
    let approved = Share { allow: BTreeSet::from([SchemaRisk::DropColumn, SchemaRisk::DropSchema]), ..portfolio };
    let shrinking = proposal(&case, &[&approved, &shop]).await.map_err(drivers)?;
    assert!(reconcile(&case, &shrinking).await?.is_empty());
    let reverted = sqlx::query_as::<_, (String, bool)>("SELECT body, to_regnamespace('archive') IS NULL FROM note").fetch_one(&mut schema).await?;
    assert_eq!(reverted, ("kept".to_owned(), true));
    assert_eq!(sqlx::query_as::<_, (String, String, String)>(basis).fetch_all(&mut admin).await?, databases);
    schema.close().await?;
    admin.close().await?;
    Ok(case.cleanup.closed().await?)
}

#[tokio::test]
async fn a_failed_declaration_leaves_no_tables_and_the_same_database_accepts_the_repaired_structure() -> Result<(), Box<dyn Error>> {
    let half = (PathBuf::from("half.sql"), b"CREATE TABLE half (x int);".to_vec());
    let broken = Share {
        extensions: BTreeSet::from([Extension::from("postgis")]),
        folder: Some(BTreeMap::from([half.clone(), (PathBuf::from("wrong.sql"), b"CREATE TABLE unresolvable (x nonexistent_type);".to_vec())])),
        ..Share::new("blog", BLOG)?
    };
    let repaired = Share { folder: Some(BTreeMap::from([half])), ..broken.clone() };
    if let Some(record) = env::var_os(CHILD_RECORD) {
        let record = record.into_string().map_err(|_| io::Error::other("invalid UTF-8 in database test input"))?;
        let (backend, held) = zirbana_document::wire::read::<(Name, Instance)>(record.as_bytes())?;
        let (docker, local) = (local_docker().await?, project(&backend, &Name::try_new("local")?));
        let plan = shares::plan(ShareRequests::Postgres(vec![repaired.desired()]), &docker, &local, &Name::try_new("postgres")?, &held, NonZero::<usize>::MIN).await;
        match env::var_os("PGOPTIONS") {
            Some(_) => assert_matches!(plan.as_ref().err().map(NEVec::split_first), Some((DriverError::Shares(ShareFailure::Options), []))),
            None => assert_eq!(changes(&plan.map_err(drivers)?), &Plan::default()),
        }
        return Ok(());
    }

    let case =
        begun("host-folder", [(BLOG, &broken.extensions)], [("blog_db", CredentialKind::Migrated), ("blog_db_read", CredentialKind::Login)].map(|(role, kind)| (role.to_owned(), kind)).into()).await?;
    let address = case.address()?;
    let first = proposal(&case, &[&broken]).await.map_err(drivers)?;
    let result = shares::apply(&case.docker, &case.project, &case.instance, &case.held, &first).await;
    assert_matches!(
        result.as_ref().err().map(NEVec::split_first),
        Some((DriverError::Docker(DockerError::Exited { command, status: 3, said, .. }), [])) if command == "psql" && said.contains("type \"nonexistent_type\" does not exist")
    );
    let mut before = login(address.server, "postgres", address.password, BLOG).await?;
    let catalog = "SELECT oid::text, to_regclass('half') IS NOT NULL, to_regclass('unresolvable') IS NOT NULL FROM pg_database WHERE datname = current_database()";
    let (identity, first_table, second_table) = sqlx::query_as::<_, (String, bool, bool)>(catalog).fetch_one(&mut before).await?;
    assert_eq!((first_table, second_table), (false, false));
    before.close().await?;
    let mend = proposal(&case, &[&repaired]).await.map_err(drivers)?;
    assert_matches!(&changes(&mend).steps[..], [Change::Apply { database, structure: Structure::Planned(plans), .. }] if database == BLOG && !plans.is_empty());
    assert!(reconcile(&case, &mend).await?.is_empty());
    let mut runtime = login(address.pooler, BLOG, case.credential(BLOG)?, BLOG).await?;
    assert_eq!(sqlx::query_as::<_, (String, bool, bool)>(catalog).fetch_one(&mut runtime).await?, (identity, true, false));
    assert_eq!(sqlx::query_scalar::<_, i32>("INSERT INTO half VALUES (31) RETURNING x").fetch_one(&mut runtime).await?, 31);
    runtime.close().await?;

    let record = json!((&case.backend, &case.held)).to_string();
    let path = "database::grants::a_failed_declaration_leaves_no_tables_and_the_same_database_accepts_the_repaired_structure";
    for variables in [
        &[("PGOPTIONS", "-c default_transaction_read_only=on")][..],
        &[("PGHOST", "/tmp"), ("PGHOSTADDR", "192.0.2.1"), ("PGSSLMODE", "require"), ("PGPORT", "1"), ("PGUSER", "nobody"), ("PGDATABASE", "none")],
    ] {
        let mut child = Command::new(env::current_exe()?);
        child.args(["--exact", path, "--nocapture"]).env(CHILD_RECORD, &record).env("DOCKER_HOST", docker_host()?).env_remove("PGOPTIONS").envs(variables.iter().copied()).kill_on_drop(true);
        let answer = timeout(Duration::from_secs(30), child.output()).await??;
        let stdout = String::from_utf8_lossy(&answer.stdout);
        assert!(answer.status.success() && stdout.contains("1 passed"), "{stdout}\n{}", String::from_utf8_lossy(&answer.stderr));
    }
    Ok(case.cleanup.closed().await?)
}

#[tokio::test]
async fn an_unavailable_login_blocks_its_database_and_retry_keeps_the_other_database() -> Result<(), Box<dyn Error>> {
    let shop = Share::new("shop", SHOP)?;
    let blog = Share::new("blog", BLOG)?;
    let claims = [SHOP, "shop_db_read", BLOG, "blog_db_read"];
    let case = begun("host-share-resume", [], claims.map(|name| (name.to_owned(), CredentialKind::Login)).into()).await?;
    let address = case.address()?;
    let wanted = [shop.desired(), blog.desired()];
    let held = claims.into_iter().collect();
    let bound = NonZero::<usize>::new(wanted.len()).unwrap_or(NonZero::<usize>::MIN);
    let credentials = claims.into_iter().map(|role| Ok::<_, ShareFailure>((role.to_owned(), case.credential(role)?))).collect::<Result<_, _>>()?;
    let observe = async || zirbana_shares::postgres::server::observe(address, &wanted, &held, &credentials, bound, 1024, None).await.map_err(|errors| io::Error::other(format!("{errors:?}")));
    let initial = observe().await?;
    let first = zirbana_shares::postgres::plan(&wanted, &initial, None, bound, &Subject::Local).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
    let missing = "blog_db_read";
    let receipts = zirbana_shares::postgres::server::apply(
        address,
        &first.steps,
        &|role| match role {
            "blog_db_read" => Err(ShareFailure::Keyless { instance: case.instance.clone(), share: role.to_owned(), word: Generated::Password }),
            _ => case.credential(role),
        },
        bound,
    )
    .await;
    assert_matches!(
        receipts.get(&Target::Role(missing)),
        Some(zirbana_shares::postgres::Applied { completed, interruption: Some(zirbana_shares::postgres::Interruption::Failed { operation: Change::CreateRole { role }, error }) })
            if completed.is_empty() && role == missing && matches!(
                error.split_first(),
                (ShareFailure::Keyless { instance, share, word: Generated::Password }, []) if instance == &case.instance && share == missing
            )
    );
    assert_matches!(
        receipts.get(&Target::Database(BLOG)),
        Some(zirbana_shares::postgres::Applied { completed, interruption: Some(zirbana_shares::postgres::Interruption::Blocked { role }) })
            if completed.is_empty() && role == missing
    );
    assert_matches!(
        receipts.get(&Target::Database(SHOP)),
        Some(zirbana_shares::postgres::Applied { completed, interruption: None })
            if completed.iter().any(|step| matches!(step, Change::CreateDatabase { name, owner } if name == SHOP && owner == SHOP))
    );

    let mut shop = login(address.server, SHOP, case.credential(SHOP)?, SHOP).await?;
    sqlx::query("CREATE TABLE receipt (value text)").execute(&mut shop).await?;
    sqlx::query("INSERT INTO receipt VALUES ('charge-37')").execute(&mut shop).await?;
    let identity = "SELECT oid::text FROM pg_database WHERE datname = current_database()";
    let original = sqlx::query_scalar::<_, String>(identity).fetch_one(&mut shop).await?;
    let retry_basis = observe().await?;
    assert!(retry_basis.shares.get(BLOG).is_some_and(|share| share.database.is_none()));
    assert!(retry_basis.shares.get(SHOP).is_some_and(|share| share.database.is_some()));
    let retry = zirbana_shares::postgres::plan(&wanted, &retry_basis, None, bound, &Subject::Local).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
    assert!(retry.steps.iter().all(|step| matches!(step.target(), Target::Role("blog_db_read") | Target::Database(BLOG))), "{retry:?}");
    let applied = zirbana_shares::postgres::server::apply(address, &retry.steps, &|role| case.credential(role), bound).await;
    assert_matches!(applied.get(&Target::Role(missing)), Some(outcome) if outcome.interruption.is_none()
        && matches!(&outcome.completed[..], [Change::CreateRole { role }, ..] if role == missing));
    assert_matches!(applied.get(&Target::Database(BLOG)), Some(outcome) if outcome.interruption.is_none()
        && outcome.completed.iter().any(|change| matches!(change, Change::CreateDatabase { name, owner } if name == BLOG && owner == BLOG)));
    let mut blog = login(address.server, missing, case.credential(missing)?, BLOG).await?;
    assert_eq!(current(&mut blog).await?, (missing.to_owned(), BLOG.to_owned(), "0".to_owned()));
    assert_eq!(sqlx::query_scalar::<_, String>(identity).fetch_one(&mut shop).await?, original);
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT value FROM receipt").fetch_one(&mut shop).await?, "charge-37");
    blog.close().await?;
    shop.close().await?;
    Ok(case.cleanup.closed().await?)
}
