use core::error::Error;
use core::num::NonZero;
use core::{assert_matches, iter};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::{env, io};

use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{Connection, PgConnection};
use tokio::process::Command;
use zirbana_deployment::{DriverError, apply_shares, plan_shares};
use zirbana_docker::{DockerError, project};
use zirbana_document::postgres::{EngineRole, Extension, engine_role};
use zirbana_document::{Generated, Name, Owner, Refusal};
use zirbana_image::ImageError;
use zirbana_shares::postgres::{Databases, Declaration, Step, Structure, read};
use zirbana_shares::{Procedure, SharesError, Steps, Wanted};
use zirbana_state::{CredentialKind, StateError};

use super::server::{Started, begun};
use crate::support::endpoint::docker_host;
use crate::support::local_docker;

#[derive(Debug, thiserror::Error)]
enum Unstarted {
    #[error("drivers failed: {0:?}")]
    Drivers(NEVec<DriverError>),
    #[error("Docker failed: {0:?}")]
    Dockers(NEVec<DockerError>),
    #[error("PostgreSQL planned steps of another member: {0:?}")]
    Member(Steps),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Store(#[from] StateError),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Shares(#[from] SharesError),
    #[error(transparent)]
    Refusal(#[from] Refusal),
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
    #[error(transparent)]
    Api(#[from] bollard::errors::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Encode(#[from] serde_json::Error),
}

impl From<NEVec<DriverError>> for Unstarted {
    fn from(value: NEVec<DriverError>) -> Self { Self::Drivers(value) }
}

impl From<NEVec<DockerError>> for Unstarted {
    fn from(value: NEVec<DockerError>) -> Self { Self::Dockers(value) }
}

struct Address<'record> {
    server: u16,
    pooler: u16,
    password: &'record SecretString,
}

fn passwords(held: &zirbana_state::Instance) -> BTreeMap<String, SecretString> {
    let roles = held.shares.iter().flat_map(|(spelling, share)| match share {
        zirbana_state::ShareCredentials::Login { password } => vec![(spelling.clone(), password.clone())],
        zirbana_state::ShareCredentials::Migrated { password, migrator } => vec![(spelling.clone(), password.clone()), (engine_role(spelling, EngineRole::Migrator), migrator.clone())],
        zirbana_state::ShareCredentials::Key { id: _, secret: _ } => Vec::new(),
    });
    roles.collect()
}

fn address(held: &zirbana_state::Instance) -> Result<Address<'_>, Unstarted> {
    let port = |port: u16| NonZero::new(port).and_then(|container| held.ports.get(&container)).map(|loopback| loopback.get()).ok_or_else(|| io::Error::other(format!("no port kept for {port}")));
    let password = held.secrets.get(&Generated::Password).ok_or_else(|| io::Error::other("no password kept"))?;
    Ok(Address { server: port(5432)?, pooler: port(6432)?, password })
}

#[derive(Clone)]
struct Share {
    owner: Owner,
    spelling: &'static str,
    extensions: BTreeSet<Extension>,
    folder: Option<BTreeMap<PathBuf, Vec<u8>>>,
    allow: Vec<String>,
    replicas: usize,
}

static EMPTY_SETTINGS: BTreeMap<String, zirbana_document::postgres::Setting> = BTreeMap::new();

fn asked(share: &Share) -> Wanted<'_> {
    Wanted {
        owner: &share.owner,
        spelling: share.spelling,
        extensions: &share.extensions,
        settings: &EMPTY_SETTINGS,
        folder: share.folder.as_ref().map(|files| Declaration { files, allow: &share.allow }),
        replicas: share.replicas,
        work: &[],
        sender_replicas: const { &BTreeMap::new() },
        bucket: None,
    }
}

async fn plan(case: &Started, instance: &Name, held: &zirbana_state::Instance, wanted: &[&Share]) -> Result<Databases, Unstarted> {
    let wanted = wanted.iter().map(|share| asked(share)).collect::<Vec<_>>();
    match plan_shares(&Procedure::Postgres, &case.docker, &case.project, instance, held, &wanted, NonZero::<usize>::MIN).await? {
        Steps::Databases(databases) => Ok(databases),
        other @ (Steps::Users(_) | Steps::Buckets(_) | Steps::Routers(_)) => Err(Unstarted::Member(other)),
    }
}

async fn login(port: u16, role: &str, password: &str, database: &str) -> Result<PgConnection, sqlx::Error> {
    let options = PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(port).username(role).password(password).database(database).ssl_mode(PgSslMode::Disable);
    PgConnection::connect_with(&options).await
}

async fn measured(admin: &mut PgConnection) -> Result<(i32, u64), sqlx::Error> {
    const FREE: &str = "CREATE TEMPORARY TABLE IF NOT EXISTS free (blocks bigint, size bigint); TRUNCATE free; \
         COPY free FROM PROGRAM 'stat --file-system --format=\"%a %S\" \"$PGDATA\"' WITH (DELIMITER ' ')";
    const REST: &str = "SELECT current_setting('max_connections')::int - current_setting('superuser_reserved_connections')::int - current_setting('reserved_connections')::int, \
         (SELECT blocks * size FROM free)";
    sqlx::raw_sql(FREE).execute(&mut *admin).await?;
    let (rest, free) = sqlx::query_as::<_, (i32, i64)>(REST).fetch_one(admin).await?;
    Ok((rest, free.cast_unsigned()))
}

fn code<T>(outcome: Result<T, sqlx::Error>) -> Result<Option<String>, sqlx::Error> {
    match outcome {
        Ok(_) => Ok(None),
        Err(sqlx::Error::Database(answer)) => Ok(answer.code().map(Cow::into_owned)),
        Err(other) => Err(other),
    }
}

fn owner(app: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: format!("app:{app}").parse()?, key: "db".parse()? }) }

#[tokio::test]
async fn database_shares_hold_their_grants_and_a_second_plan_takes_nothing() -> Result<(), Box<dyn Error>> {
    const FOLDER: [(&str, &str); 2] = [
        ("001_note.sql", "create table note (body text not null);\n"),
        ("002_item.sql", "create table item (id bigserial primary key, name text);\ncreate function answer() returns int language sql as 'select 42';\n"),
    ];
    const FOLDER_SHA256: &str = "84072bcd7e79d121860a3940967b1f2cb8bc9703a2872761f763d0d53d81015e";
    let sql = tempfile::Builder::new().prefix("zirbana-trial-front-06-s7-sql-").tempdir()?;
    stream::iter(FOLDER).then(async |(name, text)| fs_err::tokio::write(sql.path().join(name), text).await).try_collect::<()>().await?;
    fs_err::tokio::write(sql.path().join("README.md"), "# not applied\n").await?;
    let portfolio =
        Share { owner: owner("portfolio")?, spelling: "portfolio_db", extensions: BTreeSet::from([Extension::from("vector")]), folder: Some(read(sql.path()).await?), allow: Vec::new(), replicas: 2 };
    let shop = Share { owner: owner("shop")?, spelling: "shop_db", extensions: BTreeSet::new(), folder: None, allow: Vec::new(), replicas: 2 };
    let case = begun(
        "host-grants",
        [&portfolio, &shop].map(|share| (share.spelling, &share.extensions)),
        vec![
            ("portfolio_db".to_owned(), CredentialKind::Migrated),
            ("portfolio_db_read".to_owned(), CredentialKind::Login),
            ("shop_db".to_owned(), CredentialKind::Login),
            ("shop_db_read".to_owned(), CredentialKind::Login),
        ],
    )
    .await?;
    let outcome = async {
        let instance = Name::try_new("postgres")?;
        let held = case.record.instances.get(&instance).ok_or_else(|| io::Error::other("no record of the instance"))?;
        let (address, keys) = (address(held)?, passwords(held));
        let key = |role: &str| keys.get(role).map(|text| text.expose_secret().to_owned()).ok_or_else(|| io::Error::other(format!("no password of {role}")));
        let mut admin = login(address.server, "postgres", address.password.expose_secret(), "postgres").await?;
        let (rest, free) = measured(&mut admin).await?;
        let each = (rest - 14) / 2 + 1;
        let first = plan(&case, &instance, held, &[&portfolio, &shop]).await?;
        apply_shares(&case.docker, &case.project, &instance, held, &Steps::Databases(first.clone())).await?;
        let limits = "SELECT rolname::text, rolconnlimit FROM pg_roles WHERE rolname LIKE '%\\_db%' ORDER BY rolname";
        let limits = sqlx::query_as::<_, (String, i32)>(limits).fetch_all(&mut admin).await?;
        let salted = "SELECT rolname::text, rolpassword FROM pg_authid WHERE rolname LIKE '%\\_db%' ORDER BY rolname";
        let before = sqlx::query_as::<_, (String, Option<String>)>(salted).fetch_all(&mut admin).await?;
        let second = plan(&case, &instance, held, &[&portfolio, &shop]).await?;
        let after = sqlx::query_as::<_, (String, Option<String>)>(salted).fetch_all(&mut admin).await?;
        let made = sqlx::query_as::<_, (String, Option<String>)>("SELECT pg_get_userbyid(datdba)::text, shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = 'portfolio_db'")
            .fetch_one(&mut admin)
            .await?;
        admin.close().await?;
        let mut runtime = login(address.pooler, "portfolio_db", &key("portfolio_db")?, "portfolio_db").await?;
        let settings = "SELECT current_setting('idle_in_transaction_session_timeout'), (SELECT setting FROM pg_settings WHERE name = 'temp_file_limit')";
        let timed = sqlx::query_as::<_, (String, String)>(settings).fetch_one(&mut runtime).await?;
        sqlx::raw_sql("INSERT INTO note VALUES ('kept')").execute(&mut runtime).await?;
        let note = sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_one(&mut runtime).await?;
        let item = sqlx::query_scalar::<_, i64>("INSERT INTO item (name) VALUES ('mine') RETURNING id").fetch_one(&mut runtime).await?;
        let answer = sqlx::query_scalar::<_, i32>("SELECT answer()").fetch_one(&mut runtime).await?;
        let creates = code(sqlx::raw_sql("CREATE TABLE mine (x int)").execute(&mut runtime).await)?;
        runtime.close().await?;
        let mut drifted = login(address.server, "postgres", address.password.expose_secret(), "portfolio_db").await?;
        sqlx::raw_sql(
            "GRANT UPDATE ON note TO portfolio_db_read; GRANT EXECUTE ON FUNCTION answer() TO PUBLIC; GRANT CREATE ON SCHEMA public TO portfolio_db; REVOKE SELECT ON note FROM portfolio_db_read",
        )
        .execute(&mut drifted)
        .await?;
        drifted.close().await?;
        let grants = plan(&case, &instance, held, &[&portfolio, &shop]).await?;
        assert!(grants.steps.iter().any(|step| matches!(step, Step::Grant { database, .. } if database == "portfolio_db")));
        apply_shares(&case.docker, &case.project, &instance, held, &Steps::Databases(grants)).await?;
        let mut reader = login(address.server, "portfolio_db_read", &key("portfolio_db_read")?, "portfolio_db").await?;
        let default = sqlx::query_scalar::<_, String>("SHOW default_transaction_read_only").fetch_one(&mut reader).await?;
        sqlx::raw_sql("SET default_transaction_read_only = off").execute(&mut reader).await?;
        let read = sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_one(&mut reader).await?;
        let update = code(sqlx::raw_sql("UPDATE note SET body = 'changed'").execute(&mut reader).await)?;
        let execute = code(sqlx::raw_sql("SELECT answer()").execute(&mut reader).await)?;
        let role = code(sqlx::raw_sql("SET ROLE portfolio_db").execute(&mut reader).await)?;
        reader.close().await?;
        assert_eq!((default.as_str(), read.as_str(), update.as_deref(), execute.as_deref(), role.as_deref()), ("on", "kept", Some("42501"), Some("42501"), Some("42501")));
        let foreign = code(login(address.server, "shop_db", &key("shop_db")?, "portfolio_db").await)?;
        let mut watch = login(address.server, "postgres", address.password.expose_secret(), "postgres").await?;
        let (pooled, servers): (Vec<_>, BTreeSet<_>) = stream::iter(0..each - 1 - i32::try_from(shop.replicas).map_err(io::Error::other)?)
            .then(async |_| {
                let mut client = login(address.pooler, "shop_db", &key("shop_db")?, "shop_db").await?;
                sqlx::raw_sql("BEGIN").execute(&mut client).await?;
                let pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&mut client).await?;
                Ok::<_, Unstarted>((client, pid))
            })
            .try_collect::<Vec<_>>()
            .await?
            .into_iter()
            .unzip();
        let direct = stream::iter(0..shop.replicas).then(async |_| Ok::<_, Unstarted>(login(address.server, "shop_db", &key("shop_db")?, "shop_db").await?)).try_collect::<Vec<_>>().await?;
        let probe = login(address.server, "shop_db", &key("shop_db")?, "shop_db").await?;
        let past = code(login(address.server, "shop_db", &key("shop_db")?, "shop_db").await)?;
        let migrating = login(address.server, "portfolio_db_owner", &key("portfolio_db_owner")?, "portfolio_db").await?;
        let counted = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_stat_activity WHERE usename = 'shop_db'").fetch_one(&mut watch).await?;
        stream::iter(iter::chain(pooled, direct).chain([probe, migrating])).then(async |session| session.close().await).try_collect::<()>().await?;
        watch.close().await?;
        let limited = (servers.len(), past, counted);
        let mut own = login(address.pooler, "shop_db", &key("shop_db")?, "shop_db").await?;
        let owns = code(sqlx::raw_sql("CREATE TABLE mine (x int)").execute(&mut own).await)?;
        own.close().await?;
        let retire = plan(&case, &instance, held, &[&shop]).await?;
        apply_shares(&case.docker, &case.project, &instance, held, &Steps::Databases(retire.clone())).await?;
        let retired = code(login(address.pooler, "portfolio_db", &key("portfolio_db")?, "portfolio_db").await)?;
        let mut inside = login(address.server, "postgres", address.password.expose_secret(), "portfolio_db").await?;
        let kept = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note").fetch_one(&mut inside).await?;
        sqlx::raw_sql("ALTER ROLE portfolio_db PASSWORD 'not the record''s'").execute(&mut inside).await?;
        inside.close().await?;
        let back = plan(&case, &instance, held, &[&portfolio, &shop]).await?;
        apply_shares(&case.docker, &case.project, &instance, held, &Steps::Databases(back.clone())).await?;
        let returned = code(login(address.pooler, "portfolio_db", &key("portfolio_db")?, "portfolio_db").await)?;
        let mut declarations = portfolio.folder.clone().unwrap_or_default();
        declarations.insert(PathBuf::from("source.sql"), b"CREATE INDEX note_body ON note (body); CREATE SCHEMA archive; CREATE VIEW archive.notes AS SELECT body, source FROM public.note;".to_vec());
        declarations.entry(PathBuf::from("001_note.sql")).and_modify(|bytes| {
            *bytes = b"CREATE TABLE note (body text NOT NULL, source text DEFAULT 'web');".to_vec();
        });
        let expanded = Share { folder: Some(declarations), ..portfolio.clone() };
        let additive = plan(&case, &instance, held, &[&expanded, &shop]).await?;
        apply_shares(&case.docker, &case.project, &instance, held, &Steps::Databases(additive)).await?;
        let current = plan(&case, &instance, held, &[&expanded, &shop]).await?;
        assert_eq!(current.steps, Vec::<Step>::new(), "a second observation should leave no schema or role changes");
        let mut schema = login(address.server, "postgres", address.password.expose_secret(), "portfolio_db").await?;
        sqlx::raw_sql("DROP INDEX note_body").execute(&mut schema).await?;
        let repairing = plan(&case, &instance, held, &[&expanded, &shop]).await?;
        assert!(repairing.steps.iter().any(|step| matches!(step, Step::Apply { database, .. } if database == "portfolio_db")));
        apply_shares(&case.docker, &case.project, &instance, held, &Steps::Databases(repairing)).await?;
        let intact = sqlx::query_as::<_, (String, String, bool)>("SELECT body, source, to_regclass('note_body') IS NOT NULL FROM archive.notes").fetch_one(&mut schema).await?;
        assert_eq!(intact, ("kept".to_owned(), "web".to_owned(), true));
        let refused = plan(&case, &instance, held, &[&portfolio, &shop]).await;
        assert_matches!(
            refused,
            Err(Unstarted::Drivers(failures))
                if failures.iter().any(|failed| failed.to_string().contains("drop-column") && failed.to_string().contains("drop-schema"))
        );
        let approved = Share { allow: vec!["drop-column".to_owned(), "drop-schema".to_owned()], ..portfolio.clone() };
        let shrinking = plan(&case, &instance, held, &[&approved, &shop]).await?;
        apply_shares(&case.docker, &case.project, &instance, held, &Steps::Databases(shrinking)).await?;
        let reverted = sqlx::query_as::<_, (String, bool)>("SELECT body, to_regnamespace('archive') IS NULL FROM note").fetch_one(&mut schema).await?;
        assert_eq!(reverted, ("kept".to_owned(), true));
        schema.close().await?;
        let bounds = ((rest, each, free), limits, timed, limited);
        Ok::<_, Unstarted>((first, second, (before, after), made, (note, item, answer, creates), (foreign, owns), (retire, retired, kept, back, returned), bounds))
    }
    .await;
    let swept = case.cleanup.closed().await;
    let (first, second, (before, after), made, read_back, (foreign, owns), (retire, retired, kept, back, returned), ((rest, each, free), limits, timed, held)) = outcome?;
    swept?;
    let (first, second, retire, back) = (first.steps, second.steps, retire.steps, back.steps);
    let temp_limit = |connections: i32| {
        let fits = |per: i32| u64::from(per.unsigned_abs()) * 1024 * u64::from(connections.unsigned_abs()) * 2 < free;
        (0..=30).rev().map(|power| 1_i32 << power).find(|&per| fits(per)).unwrap_or_default()
    };
    let (temp, alone) = (temp_limit(each * 2 + 8), temp_limit(rest - 2));
    let bounded = |database: &str, per: i32| Step::Bound { database: database.to_owned(), temp: per };
    let limit = |role: &str, connections: i32| Step::Limit { role: role.to_owned(), connections };
    let created_role = |role: &str| Step::CreateRole { role: role.to_owned() };
    let applied = Step::Apply {
        database: "portfolio_db".to_owned(),
        structure: Structure::Declared { files: FOLDER.iter().map(|(name, text)| (PathBuf::from(name), text.as_bytes().to_vec())).collect(), allow: Vec::new() },
        hash: FOLDER_SHA256.to_owned(),
    };
    let want = vec![
        created_role("portfolio_db"),
        limit("portfolio_db", each),
        created_role("portfolio_db_owner"),
        limit("portfolio_db_owner", 2),
        created_role("portfolio_db_read"),
        limit("portfolio_db_read", 4),
        created_role("shop_db"),
        limit("shop_db", each),
        created_role("shop_db_read"),
        limit("shop_db_read", 4),
        Step::CreateDatabase { name: "portfolio_db".to_owned(), owner: "portfolio_db_owner".to_owned() },
        Step::Extensions { database: "portfolio_db".to_owned(), extensions: BTreeSet::from([Extension::from("vector")]) },
        Step::Grant { database: "portfolio_db".to_owned(), structured: true },
        bounded("portfolio_db", temp),
        applied,
        Step::CreateDatabase { name: "shop_db".to_owned(), owner: "shop_db".to_owned() },
        Step::Grant { database: "shop_db".to_owned(), structured: false },
        bounded("shop_db", temp),
    ];
    assert_eq!(first, want, "two fresh shares, the structured one owned by its migrator, its folder's files alone");
    assert_eq!((second, before.len(), before == after), (Vec::new(), 5, true), "a second plan takes nothing, and no role takes a new salt");
    assert_eq!(made, ("portfolio_db_owner".to_owned(), Some(format!("zirbana:{FOLDER_SHA256}"))), "the migrator owns it, its comment the folder's hash");
    assert_eq!(read_back, ("kept".to_owned(), 1, 42, Some("42501".to_owned())), "data and functions reach the runtime role, and structure does not");
    assert_eq!((foreign, owns), (Some("42501".to_owned()), None), "`PUBLIC` holds no `CONNECT`, and an unstructured share owns its schema");
    let pooled = usize::try_from(each - 3)?;
    assert_eq!(
        (limits, timed, held),
        (
            vec![("portfolio_db".to_owned(), each), ("portfolio_db_owner".to_owned(), 2), ("portfolio_db_read".to_owned(), 4), ("shop_db".to_owned(), each), ("shop_db_read".to_owned(), 4)],
            ("1min".to_owned(), temp.to_string()),
            (pooled, Some("53300".to_owned()), i64::from(each))
        ),
        "{rest} connections less `postgres`'s auth pool and procedure session, the migrator's probe and apply, and each runtime role's probe, halved by equal weights, \
         each limit one past its share; `shop_db`'s full pool of {pooled} servers beside its direct login probe and its 2 direct sessions, one per replica, \
         all admitted with the migrator's, the session past them refused, and its session's timeout and temporary limit in its database"
    );
    let moved = (alone != temp).then_some(());
    let retired_steps =
        [Step::Retire { role: "portfolio_db".to_owned() }, Step::Retire { role: "portfolio_db_owner".to_owned() }, Step::Retire { role: "portfolio_db_read".to_owned() }, limit("shop_db", rest - 6)];
    let retired_steps = iter::chain(retired_steps, moved.map(|()| bounded("shop_db", alone))).collect::<Vec<_>>();
    let enabled = [
        Step::EnableLogin { role: "portfolio_db".to_owned() },
        Step::EnableLogin { role: "portfolio_db_owner".to_owned() },
        Step::EnableLogin { role: "portfolio_db_read".to_owned() },
        limit("shop_db", each),
    ];
    let enabled = iter::chain(enabled, moved.map(|()| bounded("shop_db", temp))).collect::<Vec<_>>();
    assert_eq!(
        (retire, retired, kept, back, returned),
        (retired_steps, Some("08P01".to_owned()), 1, enabled, None),
        "retired with its data kept, `PgBouncer` refusing it, and asked again logging in with its held password"
    );
    Ok(())
}

#[tokio::test]
async fn a_failed_folder_leaves_its_database_fresh_and_no_variable_of_the_caller_reaches_a_session() -> Result<(), Box<dyn Error>> {
    const HANDED: &str = "ZIRBANA_TRIAL_FRONT_06_S7_RECORD";
    let half = (PathBuf::from("001.sql"), b"create table half (x int);\n".to_vec());
    let failing = BTreeMap::from([half.clone(), (PathBuf::from("002.sql"), b"CREATE TABLE unresolvable (x nonexistent_type);\n".to_vec())]);
    let blog = Share { owner: owner("blog")?, spelling: "blog_db", extensions: BTreeSet::from([Extension::from("postgis")]), folder: Some(failing), allow: Vec::new(), replicas: 1 };
    let mended = Share { folder: Some(BTreeMap::from([half])), ..blog.clone() };
    if let Some(handed) = env::var_os(HANDED) {
        let handed = handed.into_string().map_err(|text| io::Error::other(format!("a record of no UTF-8: {}", text.display())))?;
        let (backend, record) = zirbana_document::read::<(Name, zirbana_state::Instance)>(handed.as_bytes())?;
        let (docker, local) = (local_docker().await?, project(&backend, &Name::try_new("local")?));
        let seen = plan_shares(&Procedure::Postgres, &docker, &local, &Name::try_new("postgres")?, &record, &[asked(&mended)], NonZero::<usize>::MIN).await;
        match env::var_os("PGOPTIONS") {
            Some(_) => assert_matches!(&seen, Err(failures) if matches!(failures.split_first(), (DriverError::Shares(SharesError::Options), [])), "`PGOPTIONS` refused, naming the variable"),
            None => assert_matches!(&seen, Ok(Steps::Databases(Databases { steps, limits: None })) if steps.is_empty(), "`PGHOST` and the rest leave the part reached and the mended share whole"),
        }
    } else {
        let case = begun("host-folder", [(blog.spelling, &blog.extensions)], vec![("blog_db".to_owned(), CredentialKind::Migrated), ("blog_db_read".to_owned(), CredentialKind::Login)]).await?;
        let outcome = async {
            let instance = Name::try_new("postgres")?;
            let held = case.record.instances.get(&instance).ok_or_else(|| io::Error::other("no record of the instance"))?;
            let (address, keys) = (address(held)?, passwords(held));
            let mut admin = login(address.server, "postgres", address.password.expose_secret(), "postgres").await?;
            let (rest, _) = measured(&mut admin).await?;
            admin.close().await?;
            let broken = plan(&case, &instance, held, &[&blog]).await?;
            let failed = apply_shares(&case.docker, &case.project, &instance, held, &Steps::Databases(broken.clone())).await;
            let mend = plan(&case, &instance, held, &[&mended]).await?;
            apply_shares(&case.docker, &case.project, &instance, held, &Steps::Databases(mend.clone())).await?;
            let key = keys.get("blog_db").map(|text| text.expose_secret().to_owned()).ok_or_else(|| io::Error::other("no password of blog_db"))?;
            let mut runtime = login(address.pooler, "blog_db", &key, "blog_db").await?;
            let rows = code(sqlx::raw_sql("SELECT count(*) FROM half").execute(&mut runtime).await)?;
            runtime.close().await?;
            let handed = serde_json::to_string(&(&case.backend, held))?;
            let runs = stream::iter([
                &[("PGOPTIONS", "-c default_transaction_read_only=on")][..],
                &[("PGHOST", "/tmp"), ("PGHOSTADDR", "192.0.2.1"), ("PGSSLMODE", "require"), ("PGPORT", "1"), ("PGUSER", "nobody"), ("PGDATABASE", "none")],
            ])
            .then(async |variables| {
                let mut copy = Command::new(env::current_exe()?);
                copy.args(["database::grants::a_failed_folder_leaves_its_database_fresh_and_no_variable_of_the_caller_reaches_a_session", "--exact", "--nocapture"])
                    .env(HANDED, &handed)
                    .env("DOCKER_HOST", docker_host()?)
                    .envs(variables.iter().copied());
                let answer = copy.output().await?;
                let stdout = String::from_utf8_lossy(&answer.stdout);
                (answer.status.success() && stdout.contains("1 passed"))
                    .then_some(true)
                    .ok_or_else(|| io::Error::other(format!("the PostgreSQL subprocess did not pass its case: {stdout}\n{}", String::from_utf8_lossy(&answer.stderr))))
            })
            .try_collect::<Vec<_>>()
            .await?;
            Ok::<_, Unstarted>((rest, broken, failed, mend, rows, runs))
        }
        .await;
        let swept = case.cleanup.closed().await;
        let (rest, broken, failed, mend, rows, runs) = outcome?;
        swept?;
        let made = |role: &str| Step::CreateRole { role: role.to_owned() };
        let (spelled, migrator) = ("blog_db".to_owned(), "blog_db_owner".to_owned());
        let fresh = vec![
            made("blog_db"),
            Step::Limit { role: spelled.clone(), connections: rest - 7 },
            made("blog_db_owner"),
            Step::Limit { role: migrator.clone(), connections: 2 },
            made("blog_db_read"),
            Step::Limit { role: "blog_db_read".to_owned(), connections: 3 },
            Step::CreateDatabase { name: spelled.clone(), owner: migrator },
            Step::Extensions { database: spelled, extensions: BTreeSet::from([Extension::from("postgis")]) },
        ];
        assert_eq!(broken.steps.get(..8), Some(fresh.as_slice()), "a fresh structured share, its runtime role holding {rest} connections less `postgres`'s 2 and the migrator's 2");
        let failures = failed.as_ref().err().map(NEVec::split_first);
        assert_matches!(
            failures,
            Some((DriverError::Docker(DockerError::Exited { command, status: 3, said, .. }), [])) if command == "psql" && said.contains("type \"nonexistent_type\" does not exist"),
            "the folder's transaction failed as its migrator"
        );
        assert_matches!(
            &mend.steps,
            [Step::Apply { database, structure: Structure::Planned(plans), .. }]
                if database == "blog_db" && plans.len() == 1
        );
        assert_eq!((rows, runs), (None, vec![true, true]), "the mended folder's table reaches its runtime role, and the caller's `PG` variables leave the part reached");
    }
    Ok(())
}
