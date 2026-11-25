//! Slice S7 of `docs/research/phase-06-plan.md`: the database shares of a PostgreSQL development part, observed by the driver, planned by
//! `share::planned`, and carried out by the driver at the part's loopback ports, hold the roles, grants, bounds, extensions, folder, and
//! comment decisions 277, 278, 328 to 330, 337, 461 to 463, 546, 550, 551, and 566 state, and a second plan over what they left takes nothing.
//!
//! Docker of this computer is the daemon of the `docker` program's current context, Colima's on a Mac. Each case's backend is
//! `zirbana-trial-front-06-s7-<case>` with its store in a temporary folder, and each removes every container, network, and volume under its
//! project's name before it starts and after it ends. Its part runs this repository's PostgreSQL image by its pin, pulled by its routes or built to the
//! pin's digest, and kept for the next case.

#![feature(deref_patterns)]

use core::error::Error;
use core::num::{NonZero, ParseIntError};
use core::{assert_matches, slice};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::{env, io};

use bollard::query_parameters::{RemoveContainerOptions, RemoveVolumeOptions};
use nonempty_collections::NEVec;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret as _, SecretString};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{Connection as _, PgConnection};
use tokio::process::Command;
use zirbana_catalog::{Category, Machine, Member, machine, secrets};
use zirbana_drivers::docker::{Docker, DriverError, changed, daemon, observed, reached};
use zirbana_drivers::postgres::{Address, created, read};
use zirbana_drivers::procedure::ShareError;
use zirbana_executor::applied;
use zirbana_planner::docker::{HeldError, PartError, Project, network, part, planned, project, published};
use zirbana_planner::share::{Bound, Server, Step, Wanted};
use zirbana_store::{Asked, Holds, Part, Record, StoreError, drawn, ported, shared, updated};
use zirbana_types::{Generated, Name, Os, Owner, Refusal};

/// What a case fails at before it asserts.
#[derive(Debug, thiserror::Error)]
enum Unstarted {
    #[error("apply failed: {0:?}")]
    Applied(NEVec<DriverError>),
    #[error("a wanted name is held outside the project: {0:?}")]
    Held(NEVec<HeldError>),
    #[error("refused: {0:?}")]
    Planned(NEVec<Refusal>),
    #[error(transparent)]
    Part(#[from] PartError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Share(#[from] ShareError),
    #[error(transparent)]
    Refusal(#[from] Refusal),
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Port(#[from] ParseIntError),
}

/// Removes every container, network, and volume under the project's name, each Docker no longer holds removed already.
async fn cleared(docker: &Docker, backend: &Name) -> Result<(), Unstarted> {
    fn gone<T>(call: Result<T, bollard::errors::Error>) -> Result<(), bollard::errors::Error> {
        match call {
            Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
            Err(error) => Err(error),
        }
    }
    let (held, networks, listed, volumes) = observed(docker, backend).await?;
    let forced = || Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    let named = held.iter().filter_map(|container| container.name.clone()).chain(listed.into_iter().flat_map(|listed| listed.names.into_iter().flatten()));
    for name in named {
        gone(docker.remove_container(name.trim_start_matches('/'), forced()).await)?;
    }
    let project = network(&project(backend)).name;
    for name in networks.iter().filter_map(|bridge| bridge.name.as_deref()).filter(|name| *name == project) {
        gone(docker.remove_network(name).await)?;
    }
    for volume in volumes.iter().filter(|volume| volume.name.strip_prefix(project.as_str()).is_some_and(|rest| rest.starts_with('.'))) {
        gone(docker.remove_volume(&volume.name, None::<RemoveVolumeOptions>).await)?;
    }
    Ok(())
}

/// Each role's password the record holds for the instance's shares.
fn passwords(record: &Record, instance: &Name) -> BTreeMap<String, SecretString> {
    record.instances.get(instance).into_iter().flat_map(|held| held.shares.values()).flat_map(|share| share.secrets.iter().map(|(role, text)| (role.clone(), text.clone()))).collect()
}

/// The part's address: its server's and pooler's loopback ports and its superuser's password.
fn address<'record>(record: &'record Record, instance: &Name) -> Result<Address<'record>, Unstarted> {
    let held = record.instances.get(instance).ok_or_else(|| io::Error::other("no record of the instance"))?;
    let port = |port: u16| held.ports.get(&port).copied().ok_or_else(|| io::Error::other(format!("no port kept for {port}")));
    let password = held.secrets.get(&Generated::Password).ok_or_else(|| io::Error::other("no password kept"))?;
    Ok(Address { server: port(5432)?, pooler: port(6432)?, password })
}

/// One share a case wants: its owner, its spelling, its extensions, its folder's files where it states one, and its processes' replicas.
struct Share {
    owner: Owner,
    spelling: &'static str,
    extensions: BTreeSet<String>,
    folder: Option<BTreeMap<PathBuf, Vec<u8>>>,
    replicas: u16,
}

/// The steps of these shares over what the driver observes of them and of `also`, which the record holds and no request may ask.
async fn plan(address: &Address<'_>, wanted: &[&Share], also: &[&str], passwords: &BTreeMap<String, SecretString>) -> Result<Vec<Step>, Unstarted> {
    let spellings = wanted.iter().map(|share| share.spelling).chain(also.iter().copied()).collect::<BTreeSet<_>>();
    let seen: Server = zirbana_drivers::postgres::observed(address, spellings, passwords).await?;
    let wanted = wanted.iter().map(|share| Wanted {
        owner: &share.owner,
        spelling: share.spelling,
        extensions: &share.extensions,
        folder: share.folder.as_ref(),
        replicas: share.replicas,
        work: &[],
        senders: &[],
    });
    let wanted = wanted.collect::<Vec<_>>();
    zirbana_planner::share::planned(&wanted, &seen).map_err(Unstarted::Planned)
}

/// A session at `127.0.0.1:<port>` as `role` on `database`, with this password.
async fn login(port: u16, role: &str, password: &str, database: &str) -> Result<PgConnection, sqlx::Error> {
    let options = PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(port).username(role).password(password).database(database).ssl_mode(PgSslMode::Disable);
    PgConnection::connect_with(&options).await
}

/// The SQLSTATE of a refusal, or the failure itself where it is none.
fn code<T>(outcome: Result<T, sqlx::Error>) -> Result<Option<String>, sqlx::Error> {
    match outcome {
        Ok(_) => Ok(None),
        Err(sqlx::Error::Database(answer)) => Ok(answer.code().map(Cow::into_owned)),
        Err(other) => Err(other),
    }
}

/// The part of a case, started over a store of its own, and its address once the store draws each asked share's passwords.
struct Started {
    docker: Docker,
    backend: Name,
    record: Record,
    _store: tempfile::TempDir,
}

/// Clears the project of `backend`, starts its PostgreSQL part as `up` does, its secrets and ports drawn and kept under the store's lock, and
/// draws the passwords of `asks` there, the socket the daemon of the `docker` program's current context.
async fn begun(backend: &str, asks: &[(&'static str, Holds)]) -> Result<Started, Unstarted> {
    /// Changes of one step carried out at once.
    const BOUND: NonZero<usize> = NonZero::new(2).unwrap();
    /// The system Docker runs its guest on, or runs on.
    const SYSTEM: Os = cfg_select! {
        target_os = "macos" => Os::Macos,
        _ => Os::Linux,
    };
    let output = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).stderr(Stdio::inherit()).output().await?;
    let host = String::from_utf8(output.stdout).map_err(io::Error::other)?;
    let socket = host.trim_end().strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?;
    let (docker, store) = (reached(Path::new(socket))?, tempfile::Builder::new().prefix("zirbana-trial-front-06-s7-").tempdir()?);
    let (backend, instance, (category, member)) = (Name::try_new(backend)?, Name::try_new("postgres")?, (Category::RelationalDatabase, Member::Postgres));
    cleared(&docker, &backend).await?;
    let (held, networks, listed, volumes) = observed(&docker, &backend).await?;
    let (names, publishing) = (volumes.iter().map(|volume| volume.name.clone()).collect::<BTreeSet<_>>(), published(&held));
    let read = secrets(category, member).ok_or_else(|| io::Error::other("the catalog gives PostgreSQL no machine form"))?;
    let (owned, volume, asks) = (instance.clone(), format!("zirbana.{backend}.local.{instance}"), asks.to_vec());
    let record = updated(store.path(), &backend, move |record| {
        let drawn = drawn(record, &[Part { instance: owned.clone(), volume: &volume, secrets: read }], &names, UnwrapErr(SysRng)).map_err(StoreError::Lost)?;
        let secrets = drawn.instances.get(&owned).map(|drew| &drew.secrets).ok_or_else(|| io::Error::other("the store drew no record of the instance"))?;
        let Machine { server, pooler } = machine(category, member, &owned, secrets).ok_or_else(|| io::Error::other("the store drew no secret the member reads"))?;
        let ports = [Some(server.port), pooler.map(|pooler| pooler.port)].into_iter().flatten().map(|port| (&owned, port.get())).collect::<Vec<_>>();
        let asked = asks.iter().map(|(spelling, holds)| Asked { spelling, holds: *holds }).collect::<Vec<_>>();
        Ok(shared(&ported(&drawn, ports, &publishing)?.0, &owned, &asked, UnwrapErr(SysRng)))
    })
    .await?;
    let kept = record.instances.get(&instance).ok_or_else(|| io::Error::other("the store kept no record of the instance"))?;
    let formed = machine(category, member, &instance, &kept.secrets).ok_or_else(|| io::Error::other("the store kept no secret the member reads"))?;
    let image = zirbana_planner::docker::image(member, &daemon(&docker).await?)?;
    let part = part(&Project { name: &project(&backend), session: &project(&backend) }, &instance, &image, formed, &kept.ports, &[], SYSTEM)?;
    let steps = planned(&project(&backend), &[], slice::from_ref(&part), &held, &networks, &listed, &volumes).map_err(Unstarted::Held)?;
    Box::pin(applied(async |change| Box::pin(changed(&docker, change)).await, BOUND, steps)).await.map_err(Unstarted::Applied)?;
    Ok(Started { docker, backend, record, _store: store })
}

/// The owner `app:<app>.db`.
fn owner(app: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: format!("app:{app}").parse()?, key: "db".parse()? }) }

#[tokio::test]
async fn database_shares_hold_their_grants_and_a_second_plan_takes_nothing() -> Result<(), Box<dyn Error>> {
    /// The two files of `portfolio.db`'s folder: a table holding a row, then a table of a sequence and a function.
    const FOLDER: [(&str, &str); 2] = [
        ("001_note.sql", "create table note (body text not null);\ninsert into note values ('kept');\n"),
        ("002_item.sql", "create table item (id bigserial primary key, name text);\ncreate function answer() returns int language sql as 'select 42';\n"),
    ];
    /// The SHA-256 of `FOLDER`, each name and each file's bytes behind its length as eight big-endian bytes in byte order of names, by
    /// Python's `hashlib` once (decision 462).
    const FOLDER_SHA256: &str = "60aabd9abf4b1c6f79969133dc8ca69f565db4e9e1b791da69a0c6108b161b55";
    let sql = tempfile::Builder::new().prefix("zirbana-trial-front-06-s7-sql-").tempdir()?;
    for (name, text) in FOLDER {
        fs_err::tokio::write(sql.path().join(name), text).await?;
    }
    fs_err::tokio::write(sql.path().join("README.md"), "# not applied\n").await?;
    let portfolio = Share { owner: owner("portfolio")?, spelling: "portfolio_db", extensions: BTreeSet::from(["vector".to_owned()]), folder: Some(read(sql.path())?), replicas: 2 };
    let shop = Share { owner: owner("shop")?, spelling: "shop_db", extensions: BTreeSet::new(), folder: None, replicas: 2 };
    let case = begun("zirbana-trial-front-06-s7-grants", &[("portfolio_db", Holds::Migrated), ("shop_db", Holds::Login)]).await?;
    let outcome = async {
        let instance = Name::try_new("postgres")?;
        let (address, keys) = (address(&case.record, &instance)?, passwords(&case.record, &instance));
        let key = |role: &str| keys.get(role).map(|text| text.expose_secret().to_owned()).ok_or_else(|| io::Error::other(format!("no password of {role}")));
        let free = zirbana_drivers::postgres::observed(&address, [], &keys).await?.free;
        let first = plan(&address, &[&portfolio, &shop], &[], &keys).await?;
        created(&address, &first, &keys).await?;
        let mut admin = login(address.server, "postgres", address.password.expose_secret(), "postgres").await?;
        let limits = "SELECT rolname::text, rolconnlimit FROM pg_roles WHERE rolname IN ('portfolio_db', 'shop_db') ORDER BY rolname";
        let limits = sqlx::query_as::<_, (String, i32)>(limits).fetch_all(&mut admin).await?;
        let salted = "SELECT rolname::text, rolpassword FROM pg_authid WHERE rolname LIKE '%\\_db%' ORDER BY rolname";
        let before = sqlx::query_as::<_, (String, Option<String>)>(salted).fetch_all(&mut admin).await?;
        let second = plan(&address, &[&portfolio, &shop], &[], &keys).await?;
        let after = sqlx::query_as::<_, (String, Option<String>)>(salted).fetch_all(&mut admin).await?;
        let made = sqlx::query_as::<_, (String, Option<String>)>("SELECT pg_get_userbyid(datdba)::text, shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = 'portfolio_db'")
            .fetch_one(&mut admin)
            .await?;
        admin.close().await?;
        // The runtime role through `PgBouncer`: its bounds as its sessions read them, the folder's row, a row of its own by the sequence, the
        // function, and no table of its own.
        let mut runtime = login(address.pooler, "portfolio_db", &key("portfolio_db")?, "portfolio_db").await?;
        let settings = "SELECT current_setting('idle_in_transaction_session_timeout'), (SELECT setting FROM pg_settings WHERE name = 'temp_file_limit')";
        let timed = sqlx::query_as::<_, (String, String)>(settings).fetch_one(&mut runtime).await?;
        let note = sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_one(&mut runtime).await?;
        let item = sqlx::query_scalar::<_, i64>("INSERT INTO item (name) VALUES ('mine') RETURNING id").fetch_one(&mut runtime).await?;
        let answer = sqlx::query_scalar::<_, i32>("SELECT answer()").fetch_one(&mut runtime).await?;
        let creates = code(sqlx::raw_sql("CREATE TABLE mine (x int)").execute(&mut runtime).await)?;
        runtime.close().await?;
        // A role of another share is refused at the database's door, `PUBLIC` holding no `CONNECT`, and owns a table in its own.
        let foreign = code(login(address.server, "shop_db", &key("shop_db")?, "portfolio_db").await)?;
        // Two replicas of four connections each and two more, `PgBouncer`'s pooled sessions among them, then the server refusing the next.
        let (mut watch, mut sessions) = (login(address.server, "postgres", address.password.expose_secret(), "postgres").await?, Vec::new());
        let refusal = loop {
            match login(address.server, "shop_db", &key("shop_db")?, "shop_db").await {
                Ok(session) if sessions.len() < 10 => sessions.push(session),
                outcome => break code(outcome.map(drop))?,
            }
        };
        let counted = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_stat_activity WHERE usename = 'shop_db'").fetch_one(&mut watch).await?;
        for held in sessions {
            held.close().await?;
        }
        watch.close().await?;
        let held = (refusal, counted);
        let mut own = login(address.pooler, "shop_db", &key("shop_db")?, "shop_db").await?;
        let owns = code(sqlx::raw_sql("CREATE TABLE mine (x int)").execute(&mut own).await)?;
        own.close().await?;
        // Retired with its data kept, refused at login, then asked again and logging in with its held password.
        let retire = plan(&address, &[&shop], &["portfolio_db"], &keys).await?;
        created(&address, &retire, &keys).await?;
        let retired = code(login(address.pooler, "portfolio_db", &key("portfolio_db")?, "portfolio_db").await)?;
        let mut inside = login(address.server, "postgres", address.password.expose_secret(), "portfolio_db").await?;
        let kept = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note").fetch_one(&mut inside).await?;
        // A hand edit while it is retired leaves a password the record does not hold, which its return sets again in one run (decision 461).
        sqlx::raw_sql("ALTER ROLE portfolio_db PASSWORD 'not the record''s'").execute(&mut inside).await?;
        inside.close().await?;
        let back = plan(&address, &[&portfolio, &shop], &[], &keys).await?;
        created(&address, &back, &keys).await?;
        let returned = code(login(address.pooler, "portfolio_db", &key("portfolio_db")?, "portfolio_db").await)?;
        let bounds = (free, limits, timed, held);
        Ok::<_, Unstarted>((first, second, (before, after), made, (note, item, answer, creates), (foreign, owns), (retire, retired, kept, back, returned), bounds))
    }
    .await;
    // Each assertion follows the sweep, so a failing one leaves nothing of the case on Docker.
    let swept = cleared(&case.docker, &case.backend).await;
    let (first, second, (before, after), made, read_back, (foreign, owns), (retire, retired, kept, back, returned), (free, limits, timed, held)) = outcome?;
    swept?;
    // The `temp_file_limit` of the first plan: the largest power of two in kB whose product with 10 + 10 connections stays under half the free
    // volume (decision 566), and the next power of two past it.
    let temp = first.iter().find_map(|step| match step {
        Step::Bound { database: _, bound } => Some(bound.temp),
        Step::CreateRole { role: _ }
        | Step::ResetPassword { role: _ }
        | Step::EnableLogin { role: _ }
        | Step::Retire { role: _ }
        | Step::CreateDatabase { name: _, owner: _ }
        | Step::Own { database: _, owner: _ }
        | Step::Grant { database: _, owner: _ }
        | Step::CreateExtension { database: _, name: _ }
        | Step::Install { database: _, mover: _ }
        | Step::Queue { database: _, row: _ }
        | Step::Use { database: _, role: _ }
        | Step::Send { database: _, role: _ }
        | Step::Apply { database: _, files: _, hash: _ } => None,
    });
    let temp = temp.unwrap_or_default();
    let written = |per: i32| u64::from(per.unsigned_abs()) * 1024 * 20;
    assert!(
        temp.count_ones() == 1 && written(temp) * 2 < free && (temp == 1 << 30 || written(temp * 2) * 2 >= free),
        "decision 566: {temp} kB per process is the largest power of two under half of {free} free bytes shared by 20 connections"
    );
    let bounded = |database: &str, connections: i32, per: i32| Step::Bound { database: database.to_owned(), bound: Bound { connections, temp: per } };
    let created_role = |role: &str| Step::CreateRole { role: role.to_owned() };
    let applied =
        Step::Apply { database: "portfolio_db".to_owned(), files: FOLDER.iter().map(|(name, text)| (PathBuf::from(name), text.as_bytes().to_vec())).collect(), hash: FOLDER_SHA256.to_owned() };
    let want = vec![
        created_role("portfolio_db"),
        created_role("portfolio_db_owner"),
        Step::CreateDatabase { name: "portfolio_db".to_owned(), owner: "portfolio_db_owner".to_owned() },
        Step::Grant { database: "portfolio_db".to_owned(), owner: "portfolio_db_owner".to_owned() },
        bounded("portfolio_db", 10, temp),
        Step::CreateExtension { database: "portfolio_db".to_owned(), name: "vector".to_owned() },
        applied,
        created_role("shop_db"),
        Step::CreateDatabase { name: "shop_db".to_owned(), owner: "shop_db".to_owned() },
        Step::Grant { database: "shop_db".to_owned(), owner: "shop_db".to_owned() },
        bounded("shop_db", 10, temp),
    ];
    assert_eq!(first, want, "decisions 277, 329, and 337: two fresh shares, the structured one owned by its migrator, its folder's files alone");
    assert_eq!((second, before.len(), before == after), (Vec::new(), 3, true), "decision 461: a second plan takes nothing, and no role takes a new salt");
    assert_eq!(made, ("portfolio_db_owner".to_owned(), Some(FOLDER_SHA256.to_owned())), "decisions 329 and 462: the migrator owns it, its comment the folder's hash");
    assert_eq!(read_back, ("kept".to_owned(), 1, 42, Some("42501".to_owned())), "decisions 329 and 330: data and functions reach the runtime role, and structure does not");
    assert_eq!((foreign, owns), (Some("42501".to_owned()), None), "decisions 277 and 328: `PUBLIC` holds no `CONNECT`, and an unstructured share owns its schema");
    assert_eq!(
        (limits, timed, held),
        (vec![("portfolio_db".to_owned(), 10), ("shop_db".to_owned(), 10)], ("1min".to_owned(), temp.to_string()), (Some("53300".to_owned()), 10)),
        "decision 566: each runtime role's limit of its replicas' pools and two more, and its session's timeout and temporary limit in its database"
    );
    // `shop_db` asked alone holds half the connections of the two, so its temporary limit doubles, and both asked again take the first's.
    let alone = (temp * 2).min(1 << 30);
    let retired_steps = vec![bounded("shop_db", 10, alone), Step::Retire { role: "portfolio_db".to_owned() }, Step::Retire { role: "portfolio_db_owner".to_owned() }];
    let enabled = vec![Step::EnableLogin { role: "portfolio_db".to_owned() }, Step::EnableLogin { role: "portfolio_db_owner".to_owned() }, bounded("shop_db", 10, temp)];
    assert_eq!(
        (retire, retired, kept, back, returned),
        (retired_steps, Some("08P01".to_owned()), 1, enabled, None),
        "decisions 278, 461, and 463: retired with its data kept, `PgBouncer` refusing it, and asked again logging in with its held password"
    );
    Ok(())
}

#[tokio::test]
#[expect(clippy::disallowed_methods, reason = "The case hands its part's address to a copy of itself run under the caller's `PG*` variables, which no argument of a test carries")]
async fn a_failed_folder_leaves_its_database_fresh_and_no_variable_of_the_caller_reaches_a_session() -> Result<(), Box<dyn Error>> {
    /// The variable through which the case hands its part's address to a copy of itself.
    const HANDED: &str = "ZIRBANA_TRIAL_FRONT_06_S7_ADDRESS";
    // The copy's half: under `PGOPTIONS` the driver refuses before it connects, and under every other `PG*` variable it still reaches the
    // part handed to it (decision 546).
    if let Some(handed) = env::var_os(HANDED) {
        let handed = handed.into_string().map_err(|text| io::Error::other(format!("an address of no UTF-8: {}", text.display())))?;
        let (server, rest) = handed.split_once(':').ok_or_else(|| io::Error::other("no server port handed"))?;
        let (pooler, password) = rest.split_once(':').ok_or_else(|| io::Error::other("no pooler port handed"))?;
        let password = SecretString::from(password.to_owned());
        let address = Address { server: server.parse()?, pooler: pooler.parse()?, password: &password };
        let seen = zirbana_drivers::postgres::observed(&address, ["blog_db"], &BTreeMap::new()).await;
        match (env::var_os("PGOPTIONS"), seen) {
            (Some(_), seen) => assert_matches!(seen, Err(ShareError::Options), "decision 546: `PGOPTIONS` refused, naming the variable"),
            (None, seen) => assert!(seen?.shares.get("blog_db").is_some_and(|share| share.database.is_some()), "decision 546: `PGHOST` and the rest leave the part reached"),
        }
        return Ok(());
    }
    // PostGIS makes a table of its own, which leaves a database fresh (decision 462).
    let failing = BTreeMap::from([(PathBuf::from("001.sql"), b"create table half (x int);\n".to_vec()), (PathBuf::from("002.sql"), b"select 1/0;\n".to_vec())]);
    let blog = Share { owner: owner("blog")?, spelling: "blog_db", extensions: BTreeSet::from(["postgis".to_owned()]), folder: Some(failing), replicas: 1 };
    let case = begun("zirbana-trial-front-06-s7-folder", &[("blog_db", Holds::Migrated)]).await?;
    let outcome = async {
        let instance = Name::try_new("postgres")?;
        let (address, keys) = (address(&case.record, &instance)?, passwords(&case.record, &instance));
        // A folder that fails leaves its database with no comment and no relation but its extension's, which the next plan takes as fresh.
        let broken = plan(&address, &[&blog], &[], &keys).await?;
        let failed = created(&address, &broken, &keys).await;
        let mended = Share { folder: Some(BTreeMap::from([(PathBuf::from("001.sql"), b"create table half (x int);\n".to_vec())])), ..blog };
        let mend = plan(&address, &[&mended], &[], &keys).await?;
        created(&address, &mend, &keys).await?;
        let key = keys.get("blog_db").map(|text| text.expose_secret().to_owned()).ok_or_else(|| io::Error::other("no password of blog_db"))?;
        let mut runtime = login(address.pooler, "blog_db", &key, "blog_db").await?;
        let rows = code(sqlx::raw_sql("SELECT count(*) FROM half").execute(&mut runtime).await)?;
        runtime.close().await?;
        let handed = format!("{}:{}:{}", address.server, address.pooler, address.password.expose_secret());
        let mut runs = Vec::new();
        for variables in [
            &[("PGOPTIONS", "-c default_transaction_read_only=on")][..],
            &[("PGHOST", "/tmp"), ("PGHOSTADDR", "192.0.2.1"), ("PGSSLMODE", "require"), ("PGPORT", "1"), ("PGUSER", "nobody"), ("PGDATABASE", "none")],
        ] {
            let mut copy = Command::new(env::current_exe()?);
            copy.args(["a_failed_folder_leaves_its_database_fresh_and_no_variable_of_the_caller_reaches_a_session", "--exact", "--nocapture"]).env(HANDED, &handed).envs(variables.iter().copied());
            runs.push(copy.status().await?.success());
        }
        Ok::<_, Unstarted>((broken, failed, mend, rows, runs))
    }
    .await;
    let swept = cleared(&case.docker, &case.backend).await;
    let (broken, failed, mend, rows, runs) = outcome?;
    swept?;
    let made = |role: &str| Step::CreateRole { role: role.to_owned() };
    let (spelled, migrator) = ("blog_db".to_owned(), "blog_db_owner".to_owned());
    let fresh = vec![made("blog_db"), made("blog_db_owner"), Step::CreateDatabase { name: spelled.clone(), owner: migrator.clone() }, Step::Grant { database: spelled, owner: migrator }];
    assert_eq!(broken.get(..4), Some(fresh.as_slice()), "a fresh structured share");
    assert_matches!(broken.get(4), Some(Step::Bound { database, bound: Bound { connections: 6, temp: _ } }) if database == "blog_db", "decision 566: its runtime role's bound");
    assert_matches!(failed, Err(ShareError::Postgres { role, database, source: _ }) if role == "blog_db_owner" && database == "blog_db", "the folder's transaction failed as its migrator");
    assert_matches!(&mend, [Step::Apply { database, files, hash: _ }] if database == "blog_db" && files.len() == 1, "decision 462: a failed folder's database takes its folder as fresh");
    assert_eq!((rows, runs), (None, vec![true, true]), "the mended folder's table reaches its runtime role, and decision 546 holds under the caller's variables");
    Ok(())
}
