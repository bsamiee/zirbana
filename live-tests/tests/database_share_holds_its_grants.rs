#![feature(deref_patterns)]

use core::error::Error;
use core::num::NonZero;
use core::{assert_matches, iter, slice};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::{env, io};

use bollard::query_parameters::{RemoveContainerOptions, RemoveVolumeOptions};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use nonempty_collections::NEVec;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret as _, SecretString};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{Connection as _, PgConnection};
use tokio::process::Command;
use zirbana_deployment::{DriverError, applied, apply_shares, plan_shares};
use zirbana_docker::{Docker, DockerError, Formed, Project, ProjectObservation, belongs, changed, fronts, network, observe_daemon, observe_project, parts, planned, project, published, reached};
use zirbana_document::postgres::{EngineRole, Extension, engine_role};
use zirbana_document::{Category, Generated, Member, Name, Owner, Refusal, ServiceMode, form};
use zirbana_image::{Image, ImageError, acquire, select_acquisitions};
use zirbana_plan::Front;
use zirbana_shares::postgres::{Databases, Step, read};
use zirbana_shares::traefik::fronted;
use zirbana_shares::{Call, Procedure, SharesError, Steps, Wanted};
use zirbana_state::{CredentialKind, CredentialRequest, Record, StateError, assign_ports, draw_credentials, draw_secrets, update};

use crate::endpoint::guested;

#[path = "support/endpoint.rs"]
mod endpoint;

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

async fn cleared(docker: &Docker, backend: &Name) -> Result<(), Unstarted> {
    fn gone<T>(call: Result<T, bollard::errors::Error>) -> Result<(), bollard::errors::Error> {
        match call {
            Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
            Err(error) => Err(error),
        }
    }
    let project = project(backend, &Name::try_new("local").map_err(io::Error::other)?);
    let ProjectObservation { containers: held, networks, listed, volumes } = observe_project(docker, &project, NonZero::<usize>::MIN).await?;
    let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    let named = held.iter().filter_map(|container| container.name.clone()).chain(listed.into_iter().flat_map(|listed| listed.names.into_iter().flatten()));
    stream::iter(named).then(async |name| gone(docker.remove_container(name.trim_start_matches('/'), forced()).await)).try_collect::<()>().await?;
    let owned = project.clone();
    let project = network(&project).name;
    stream::iter(networks.iter().filter(|bridge| belongs(bridge.labels.as_ref(), &owned)).filter_map(|bridge| bridge.name.as_deref()))
        .then(async |name| gone(docker.remove_network(name).await))
        .try_collect::<()>()
        .await?;
    stream::iter(volumes.iter().filter(|volume| volume.name.strip_prefix(&project).is_some_and(|rest| rest.starts_with('.'))))
        .then(async |volume| gone(docker.remove_volume(&volume.name, None::<RemoveVolumeOptions>).await))
        .try_collect::<()>()
        .await?;
    Ok(())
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

struct Share {
    owner: Owner,
    spelling: &'static str,
    extensions: BTreeSet<Extension>,
    folder: Option<BTreeMap<PathBuf, Vec<u8>>>,
    replicas: usize,
}

const fn asked(share: &Share) -> Wanted<'_> {
    Wanted { owner: &share.owner, spelling: share.spelling, extensions: &share.extensions, folder: share.folder.as_ref(), replicas: share.replicas, work: &[], lock: false }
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

struct Started {
    docker: Docker,
    project: Project,
    backend: Name,
    record: Record,
    _store: tempfile::TempDir,
}

async fn local() -> Result<Docker, Unstarted> { Ok(reached(&guested().await?)?) }

async fn begun(backend: &str, asks: &[(&'static str, CredentialKind)]) -> Result<Started, Unstarted> {
    const BOUND: NonZero<usize> = NonZero::new(2).unwrap();
    let (docker, store) = (local().await?, tempfile::Builder::new().prefix("zirbana-trial-front-06-s7-").tempdir()?);
    let (backend, instance, (category, member)) = (Name::try_new(backend)?, Name::try_new("postgres")?, (Category::RelationalDatabase, Member::Postgres));
    cleared(&docker, &backend).await?;
    let project = project(&backend, &Name::try_new("local").map_err(io::Error::other)?);
    let seen = observe_project(&docker, &project, BOUND).await?;
    let (names, publishing) = (seen.volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>(), published(&seen.containers));
    let stated = form(category, member).ok_or_else(|| io::Error::other("the catalog gives PostgreSQL no machine form"))?;
    let (owned, volume, asks) = (instance.clone(), format!("zirbana.{backend}.local.{instance}"), asks.to_vec());
    let (record, ()) = update(store.path(), &backend, move |record| {
        let drawn =
            draw_secrets(record, &[CredentialRequest { instance: owned.clone(), volume: Some(volume.as_str()), secrets: stated.secrets() }], &names, UnwrapErr(SysRng)).map_err(StateError::Lost)?;
        let secrets = drawn.instances.get(&owned).map(|drew| &drew.secrets).ok_or_else(|| io::Error::other("the store drew no record of the instance"))?;
        let units = stated.services(&owned, ServiceMode::Deployed, secrets).map_err(|missing| io::Error::other(format!("the store drew no secret the member reads: {missing:?}")))?;
        let ports = units.iter().map(|unit| (&owned, unit.port)).collect::<Vec<_>>();
        let asked = asks.iter().copied();
        Ok((draw_credentials(&assign_ports(&drawn, ports, &publishing, &BTreeSet::new())?.0, &owned, asked, UnwrapErr(SysRng)), ()))
    })
    .await?;
    let kept = record.instances.get(&instance).ok_or_else(|| io::Error::other("the store kept no record of the instance"))?;
    let formed = stated.services(&instance, ServiceMode::Deployed, &kept.secrets).map_err(|missing| io::Error::other(format!("the store kept no secret the member reads: {missing:?}")))?;
    let daemon = observe_daemon(&docker).await?;
    let pinned = Image::resolve(member);
    let formed = vec![Formed { instance: instance.clone(), image: pinned.selector(), category, member, services: formed, ports: &kept.ports }];
    let fronting = fronts(&formed)?;
    let (flags, upload) = fronted(&fronting.iter().map(|(name, port)| Front { name, port: *port }).collect::<Vec<_>>())?;
    let part = parts(&project, formed, &[], &daemon, &flags, &upload)?.into_iter().next().ok_or_else(|| io::Error::other("`parts` gave no machine of the one part"))?;
    let steps = planned(&project, &[], slice::from_ref(&part), &seen)?;
    let applying =
        applied::<_, _, DriverError>(async |pulled| acquire(&docker, &pulled).await, async |change| Box::pin(changed(&docker, change)).await, BOUND, select_acquisitions(&steps, [&pinned]), steps);
    Box::pin(applying).await.map_err(Unstarted::Drivers)?;
    Ok(Started { docker, project, backend, record, _store: store })
}

fn owner(app: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: format!("app:{app}").parse()?, key: "db".parse()? }) }

#[tokio::test]
async fn database_shares_hold_their_grants_and_a_second_plan_takes_nothing() -> Result<(), Box<dyn Error>> {
    const FOLDER: [(&str, &str); 2] = [
        ("001_note.sql", "create table note (body text not null);\ninsert into note values ('kept');\n"),
        ("002_item.sql", "create table item (id bigserial primary key, name text);\ncreate function answer() returns int language sql as 'select 42';\n"),
    ];
    const FOLDER_SHA256: &str = "60aabd9abf4b1c6f79969133dc8ca69f565db4e9e1b791da69a0c6108b161b55";
    let sql = tempfile::Builder::new().prefix("zirbana-trial-front-06-s7-sql-").tempdir()?;
    stream::iter(FOLDER).then(async |(name, text)| fs_err::tokio::write(sql.path().join(name), text).await).try_collect::<()>().await?;
    fs_err::tokio::write(sql.path().join("README.md"), "# not applied\n").await?;
    let portfolio = Share { owner: owner("portfolio")?, spelling: "portfolio_db", extensions: BTreeSet::from([Extension::Vector]), folder: Some(read(sql.path()).await?), replicas: 2 };
    let shop = Share { owner: owner("shop")?, spelling: "shop_db", extensions: BTreeSet::new(), folder: None, replicas: 2 };
    let case = begun("zirbana-trial-front-06-s7-grants", &[("portfolio_db", CredentialKind::Migrated), ("shop_db", CredentialKind::Login)]).await?;
    let outcome = async {
        let instance = Name::try_new("postgres")?;
        let held = case.record.instances.get(&instance).ok_or_else(|| io::Error::other("no record of the instance"))?;
        let (address, keys) = (address(held)?, passwords(held));
        let key = |role: &str| keys.get(role).map(|text| text.expose_secret().to_owned()).ok_or_else(|| io::Error::other(format!("no password of {role}")));
        let mut admin = login(address.server, "postgres", address.password.expose_secret(), "postgres").await?;
        let (rest, free) = measured(&mut admin).await?;
        let each = (rest - 6) / 2 + 1;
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
        let note = sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_one(&mut runtime).await?;
        let item = sqlx::query_scalar::<_, i64>("INSERT INTO item (name) VALUES ('mine') RETURNING id").fetch_one(&mut runtime).await?;
        let answer = sqlx::query_scalar::<_, i32>("SELECT answer()").fetch_one(&mut runtime).await?;
        let creates = code(sqlx::raw_sql("CREATE TABLE mine (x int)").execute(&mut runtime).await)?;
        runtime.close().await?;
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
        let past = code(login(address.server, "shop_db", &key("shop_db")?, "shop_db").await)?;
        let migrating = login(address.server, "portfolio_db_owner", &key("portfolio_db_owner")?, "portfolio_db").await?;
        let counted = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_stat_activity WHERE usename = 'shop_db'").fetch_one(&mut watch).await?;
        stream::iter(iter::chain(pooled, direct).chain([migrating])).then(async |session| session.close().await).try_collect::<()>().await?;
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
        let bounds = ((rest, each, free), limits, timed, limited);
        Ok::<_, Unstarted>((first, second, (before, after), made, (note, item, answer, creates), (foreign, owns), (retire, retired, kept, back, returned), bounds))
    }
    .await;
    let swept = cleared(&case.docker, &case.backend).await;
    let (first, second, (before, after), made, read_back, (foreign, owns), (retire, retired, kept, back, returned), ((rest, each, free), limits, timed, held)) = outcome?;
    swept?;
    let (first, second, retire, back) = (first.steps, second.steps, retire.steps, back.steps);
    let temp_limit = |connections: i32| {
        let fits = |per: i32| u64::from(per.unsigned_abs()) * 1024 * u64::from(connections.unsigned_abs()) * 2 < free;
        (0..=30).rev().map(|power| 1_i32 << power).find(|&per| fits(per)).unwrap_or_default()
    };
    let (temp, alone) = (temp_limit(each * 2), temp_limit(rest - 2));
    let bounded = |database: &str, per: i32| Step::Bound { database: database.to_owned(), temp: per };
    let limit = |role: &str, connections: i32| Step::Limit { role: role.to_owned(), connections };
    let created_role = |role: &str| Step::CreateRole { role: role.to_owned() };
    let applied =
        Step::Apply { database: "portfolio_db".to_owned(), files: FOLDER.iter().map(|(name, text)| (PathBuf::from(name), text.as_bytes().to_vec())).collect(), hash: FOLDER_SHA256.to_owned() };
    let want = vec![
        created_role("portfolio_db"),
        limit("portfolio_db", each),
        created_role("portfolio_db_owner"),
        limit("portfolio_db_owner", 2),
        created_role("shop_db"),
        limit("shop_db", each),
        Step::CreateDatabase { name: "portfolio_db".to_owned(), owner: "portfolio_db_owner".to_owned() },
        Step::Grant { database: "portfolio_db".to_owned(), structured: true },
        bounded("portfolio_db", temp),
        Step::CreateExtension { database: "portfolio_db".to_owned(), name: Extension::Vector },
        applied,
        Step::CreateDatabase { name: "shop_db".to_owned(), owner: "shop_db".to_owned() },
        Step::Grant { database: "shop_db".to_owned(), structured: false },
        bounded("shop_db", temp),
    ];
    assert_eq!(first, want, "two fresh shares, the structured one owned by its migrator, its folder's files alone");
    assert_eq!((second, before.len(), before == after), (Vec::new(), 3, true), "a second plan takes nothing, and no role takes a new salt");
    assert_eq!(made, ("portfolio_db_owner".to_owned(), Some(FOLDER_SHA256.to_owned())), "the migrator owns it, its comment the folder's hash");
    assert_eq!(read_back, ("kept".to_owned(), 1, 42, Some("42501".to_owned())), "data and functions reach the runtime role, and structure does not");
    assert_eq!((foreign, owns), (Some("42501".to_owned()), None), "`PUBLIC` holds no `CONNECT`, and an unstructured share owns its schema");
    let pooled = usize::try_from(each - 3)?;
    assert_eq!(
        (limits, timed, held),
        (
            vec![("portfolio_db".to_owned(), each), ("portfolio_db_owner".to_owned(), 2), ("shop_db".to_owned(), each)],
            ("1min".to_owned(), temp.to_string()),
            (pooled, Some("53300".to_owned()), i64::from(each))
        ),
        "{rest} connections less `postgres`'s auth pool and procedure session, the migrator's probe and apply, and each runtime role's probe, halved by equal weights, \
         each limit one past its share; `shop_db`'s full pool of {pooled} servers beside its probe's server and its 2 direct sessions, one per replica, \
         all admitted with the migrator's, the session past them refused, and its session's timeout and temporary limit in its database"
    );
    let moved = (alone != temp).then_some(());
    let retired_steps = [Step::Retire { role: "portfolio_db".to_owned() }, Step::Retire { role: "portfolio_db_owner".to_owned() }, limit("shop_db", rest - 2)];
    let retired_steps = iter::chain(retired_steps, moved.map(|()| bounded("shop_db", alone))).collect::<Vec<_>>();
    let enabled = [Step::EnableLogin { role: "portfolio_db".to_owned() }, Step::EnableLogin { role: "portfolio_db_owner".to_owned() }, limit("shop_db", each)];
    let enabled = iter::chain(enabled, moved.map(|()| bounded("shop_db", temp))).collect::<Vec<_>>();
    assert_eq!(
        (retire, retired, kept, back, returned),
        (retired_steps, Some("08P01".to_owned()), 1, enabled, None),
        "retired with its data kept, `PgBouncer` refusing it, and asked again logging in with its held password"
    );
    Ok(())
}

#[tokio::test]
#[expect(clippy::disallowed_methods, reason = "The case hands its part's address to a copy of itself run under the caller's `PG*` variables, which no argument of a test carries")]
async fn a_failed_folder_leaves_its_database_fresh_and_no_variable_of_the_caller_reaches_a_session() -> Result<(), Box<dyn Error>> {
    const HANDED: &str = "ZIRBANA_TRIAL_FRONT_06_S7_RECORD";
    const BACKEND: &str = "zirbana-trial-front-06-s7-folder";
    let half = (PathBuf::from("001.sql"), b"create table half (x int);\n".to_vec());
    let failing = BTreeMap::from([half.clone(), (PathBuf::from("002.sql"), b"select 1/0;\n".to_vec())]);
    let blog = Share { owner: owner("blog")?, spelling: "blog_db", extensions: BTreeSet::from([Extension::Postgis]), folder: Some(failing), replicas: 1 };
    let mended = Share { owner: blog.owner.clone(), spelling: blog.spelling, extensions: blog.extensions.clone(), folder: Some(BTreeMap::from([half])), replicas: blog.replicas };
    if let Some(handed) = env::var_os(HANDED) {
        let handed = handed.into_string().map_err(|text| io::Error::other(format!("a record of no UTF-8: {}", text.display())))?;
        let record = zirbana_document::read::<zirbana_state::Instance>(handed.as_bytes())?;
        let (docker, local) = (local().await?, project(&Name::try_new(BACKEND)?, &Name::try_new("local")?));
        let seen = plan_shares(&Procedure::Postgres, &docker, &local, &Name::try_new("postgres")?, &record, &[asked(&mended)], NonZero::<usize>::MIN).await;
        match env::var_os("PGOPTIONS") {
            Some(_) => assert_matches!(&seen, Err(failures) if matches!(failures.split_first(), (DriverError::Shares(SharesError::Options), [])), "`PGOPTIONS` refused, naming the variable"),
            None => assert_matches!(&seen, Ok(Steps::Databases(Databases { steps, limits: None })) if steps.is_empty(), "`PGHOST` and the rest leave the part reached and the mended share whole"),
        }
    } else {
        let case = begun(BACKEND, &[("blog_db", CredentialKind::Migrated)]).await?;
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
            let handed = serde_json::to_string(held)?;
            let runs = stream::iter([
                &[("PGOPTIONS", "-c default_transaction_read_only=on")][..],
                &[("PGHOST", "/tmp"), ("PGHOSTADDR", "192.0.2.1"), ("PGSSLMODE", "require"), ("PGPORT", "1"), ("PGUSER", "nobody"), ("PGDATABASE", "none")],
            ])
            .then(async |variables| {
                let mut copy = Command::new(env::current_exe()?);
                copy.args(["a_failed_folder_leaves_its_database_fresh_and_no_variable_of_the_caller_reaches_a_session", "--exact", "--nocapture"]).env(HANDED, &handed).envs(variables.iter().copied());
                io::Result::Ok(copy.status().await?.success())
            })
            .try_collect::<Vec<_>>()
            .await?;
            Ok::<_, Unstarted>((rest, broken, failed, mend, rows, runs))
        }
        .await;
        let swept = cleared(&case.docker, &case.backend).await;
        let (rest, broken, failed, mend, rows, runs) = outcome?;
        swept?;
        let made = |role: &str| Step::CreateRole { role: role.to_owned() };
        let (spelled, migrator) = ("blog_db".to_owned(), "blog_db_owner".to_owned());
        let fresh = vec![
            made("blog_db"),
            Step::Limit { role: spelled.clone(), connections: rest - 4 },
            made("blog_db_owner"),
            Step::Limit { role: migrator.clone(), connections: 2 },
            Step::CreateDatabase { name: spelled.clone(), owner: migrator },
            Step::Grant { database: spelled, structured: true },
        ];
        assert_eq!(broken.steps.get(..6), Some(fresh.as_slice()), "a fresh structured share, its runtime role holding {rest} connections less `postgres`'s 2 and the migrator's 2");
        let failures = failed.as_ref().err().map(NEVec::split_first);
        assert_matches!(
            failures,
            Some((DriverError::Shares(SharesError::Postgres { call: Call::Postgres { role, database }, source: _ }), [])) if role == "blog_db_owner" && database == "blog_db",
            "the folder's transaction failed as its migrator"
        );
        assert_matches!(&mend.steps, [Step::Apply { database, files, hash: _ }] if database == "blog_db" && files.len() == 1, "a failed folder's database takes its folder as fresh");
        assert_eq!((rows, runs), (None, vec![true, true]), "the mended folder's table reaches its runtime role, and the caller's `PG` variables leave the part reached");
    }
    Ok(())
}
