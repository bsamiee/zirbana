use core::error::Error;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;
use std::net::TcpListener;

use futures::future::join;
use secrecy::SecretString;
use serde::Deserialize;
use sqlx::postgres::PgPoolOptions;
use sqlx::{Connection, PgConnection, PgExecutor, Row};
use tokio::time::timeout;
use zirbana::app::source::ImageDigest;
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_docker::{Docker, DockerError, Host, Project};
use zirbana_faults::{Fault, sweep, wire};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::databases::ServerPlan;
use zirbana_postgres::docker::{Configuration, Container, sample};
use zirbana_postgres::pgbouncer::PoolerSample;
use zirbana_postgres::roles::{LoginSpec, RoleNames};
use zirbana_postgres::{DatabaseChange, DatabaseSpec, Endpoints, PostgresError, Server, ServerSpec};
use zirbana_registry::PinnedImage;

use super::declared::Declared;
use super::server::{login, options, sqlstate, until};
use crate::support::endpoint::local_docker;
use crate::support::{home, own_project, shared, unique};

// --- [VALUES] --------------------------------------------------------------------------

const MEMORY: NonZero<u64> = NonZero::new(1 << 30).unwrap();

const PATIENCE: Duration = Duration::from_secs(30);

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) struct Own {
    pub(super) ports: [NonZero<u16>; 2],
    docker: Docker,
    project: Project,
    image: PinnedImage,
    password: SecretString,
}

impl Own {
    pub(super) async fn start(purpose: &str, image: &ImageDigest, settings: &BTreeMap<String, String>) -> Result<Self, Box<dyn Error>> {
        let (docker, project) = (local_docker().await?, Project::new(NAMESPACE, unique(purpose)));
        own_project(&docker, &project.to_string())?;
        let mut own = Self { ports: unused()?, docker, project, image: PinnedImage::new(&image.reference, image.digest.clone(), None), password: "zirbana\"trial".into() };
        loop {
            let started = Box::pin(own.server().run(&own.configuration(settings))).await;
            match started {
                Err(PostgresError::Docker(deref!(DockerError::PortAllocated { .. }))) => own.ports = unused()?,
                outcome => break Ok(outcome.map(|()| own)?),
            }
        }
    }

    const fn server(&self) -> Server<'_> {
        let [server, pooler] = self.ports;
        let container = Container { docker: &self.docker, project: &self.project, name: "postgres" };
        Server { endpoints: Endpoints { server, pooler: Some(pooler), password: &self.password, container: Some(container), .. }, owner: "tests", concurrency: const { NonZero::new(2).unwrap() }, .. }
    }

    const fn configuration<'held>(&'held self, settings: &'held BTreeMap<String, String>) -> Configuration<'held> { Configuration { image: &self.image, settings, memory: Some(MEMORY) } }

    pub(super) async fn login(&self, port: NonZero<u16>, database: &str) -> Result<PgConnection, sqlx::Error> { login(port, "postgres", &self.password, database).await }

    async fn reconciled(&self, spec: &ServerSpec<'_>, drain: Duration) -> Result<ServerPlan, PostgresError> {
        let server = Server { drain, ..self.server() };
        let roles = spec.databases.iter().flat_map(|database| database.roles.iter()).chain(spec.logins.iter().map(|login| login.role));
        let credentials = roles.map(|role| (role.to_owned(), &self.password)).collect();
        server.reconcile(spec, &credentials).await?;
        let (observed, unread) = server.observe(spec, &credentials).await?;
        let (plan, failures) = server.plan(spec, &observed, unread).await;
        failures.into_values().next().map_or(Ok(plan), Err)
    }
}

fn unused() -> io::Result<[NonZero<u16>; 2]> {
    let (one, two) = (TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?, TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?);
    let port = |held: &TcpListener| NonZero::new(held.local_addr()?.port()).ok_or_else(|| io::Error::other("the system gave port 0"));
    Ok([port(&one)?, port(&two)?])
}

fn requested<'held>(roles: &'held RoleNames, settings: &'held BTreeMap<String, String>, replicas: usize) -> DatabaseSpec<'held> {
    DatabaseSpec { name: &roles.writer, roles, extensions: const { &BTreeMap::new() }, settings, schema: None, replicas, .. }
}

fn with(settings: &BTreeMap<String, String>, changed: &[(&str, &str)]) -> BTreeMap<String, String> {
    settings.clone().into_iter().chain(changed.iter().map(|&(name, value)| (name.to_owned(), value.to_owned()))).collect()
}

fn stated(settings: &[(&str, &str)]) -> BTreeMap<String, String> { with(&BTreeMap::new(), settings) }

async fn held(executor: impl PgExecutor<'_>, wanted: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>, sqlx::Error> {
    let names = wanted.keys().cloned().collect::<Vec<_>>();
    let rows = sqlx::query_as::<_, (String, String)>("SELECT name, current_setting(name) FROM unnest($1::text[]) given(name)").bind(names).fetch_all(executor).await?;
    Ok(rows.into_iter().collect())
}

async fn lines(connection: &mut PgConnection, statement: &'static str) -> Result<BTreeSet<String>, sqlx::Error> { Ok(sqlx::query_scalar(statement).fetch_all(connection).await?.into_iter().collect()) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SETTINGS]

#[tokio::test]
async fn a_setting_takes_effect_or_the_former_server_keeps_serving() -> Result<(), Box<dyn Error>> {
    let first = stated(&[("log_disconnections", "off"), ("log_line_prefix", "it's \\ 5\n"), ("log_min_duration_statement", "500ms"), ("max_connections", "40"), ("shop.region", "eu")]);
    let own = Own::start("host-settings", ServiceEngine::Postgres.image(), &first).await?;
    let ([direct, pooled], server) = (own.ports, own.server());
    let mut session = own.login(direct, "postgres").await?;
    let sized = with(&first, &[("shared_buffers", "256MB")]);
    assert_eq!(held(&mut session, &sized).await?, sized, "the first start, with a quarter of the memory");
    let client = PgPoolOptions::new().max_connections(1).connect_lazy_with(options(pooled, "postgres", &own.password, "postgres"));
    assert_eq!(held(&client, &first).await?, first, "a pooled session of the first start");

    let second = stated(&[("log_disconnections", "on"), ("max_connections", "40"), ("shop.region", "us")]);
    Box::pin(server.run(&Configuration { memory: NonZero::new(MEMORY.get() + (1 << 26)), ..own.configuration(&second) })).await?;
    let reloaded = with(&second, &[("log_min_duration_statement", "-1"), ("shared_buffers", "256MB")]);
    assert_eq!(held(&client, &reloaded).await?, reloaded, "a pooled session after a reload, where a withdrawn setting returns to its default");
    session.ping().await.map_err(|ended| format!("a reload ended an open session: {ended}"))?;

    let roles = RoleNames::derived("shop");
    let limited = async |limit: &str, drain| {
        let settings = stated(&[("statement_timeout", limit), ("temp_file_limit", "1GB")]);
        own.reconciled(&ServerSpec { databases: &[requested(&roles, &settings, 1)], logins: &[], recorded: const { &BTreeMap::new() } }, drain).await
    };
    assert_eq!(limited("1s", PATIENCE).await?, ServerPlan::default(), "a plan of the applied database");
    let mut shopper = login(pooled, "shop", &own.password, "shop").await?;
    sqlx::raw_sql("BEGIN").execute(&mut shopper).await?;
    let undrained = limited("2s", Duration::from_millis(100)).await?;
    assert!(matches!(undrained.changes.as_slice(), [DatabaseChange::Configure { .. }]), "{undrained:?} while a pooled transaction keeps the former value");
    sqlx::raw_sql("COMMIT").execute(&mut shopper).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SHOW statement_timeout").fetch_one(&mut shopper).await?, "2s", "the next transaction of the same client");
    assert_eq!(limited("2s", PATIENCE).await?, ServerPlan::default(), "a plan after the drain");

    sqlx::raw_sql("ALTER SYSTEM SET work_mem = '5MB'").execute(&mut session).await?;
    let foreign = Box::pin(Server { system: Some(1), ..server }.run(&own.configuration(&first))).await;
    assert!(matches!(foreign, Err(PostgresError::ClusterMismatch { expected: 1, .. })), "{foreign:?} from another cluster than the recorded one");
    for (name, value) in [("work_mem", "6MB"), ("block_size", "4096"), ("nonexistent_setting", "on"), ("log_min_duration_statement", "often"), ("max_connections", "many")] {
        let refused = Box::pin(server.run(&own.configuration(&with(&second, &[(name, value)])))).await;
        assert!(matches!(&refused, Err(failure) if Report::new(failure).to_string().contains(name)), "{refused:?} for {name} = {value}");
        assert_eq!(held(&mut own.login(direct, "postgres").await?, &second).await?, second, "the server after {name} = {value}");
        let left = server.setting_changes(&own.configuration(&second)).await?;
        assert!(left.loaded && [&left.reload, &left.restart, &left.reconnect].into_iter().all(BTreeSet::is_empty), "{left:?} in the file after {name} = {value}");
    }

    let third = with(&second, &[("max_connections", "60")]);
    Box::pin(server.run(&own.configuration(&third))).await?;
    for port in own.ports {
        assert_eq!(held(&mut own.login(port, "postgres").await?, &third).await?, third, "port {port} after a restart");
    }

    let (Host::Socket(api) | Host::VirtualMachine(api)) = own.docker.host() else { return Err("Docker has no local socket".into()) };
    let swept = sweep(Fault::KilledAfter, 1, async |line| {
        let folder = home()?;
        let socket = folder.path().join("docker.sock");
        let _api = wire::http(&socket, api, line, |method| !method.is_safe())?;
        let (server_port, _server) = wire::postgres(format!("127.0.0.1:{direct}"), line).await?;
        let (pooler_port, _pooler) = wire::postgres(format!("127.0.0.1:{pooled}"), line).await?;
        let docker = Docker::connect(Host::socket(&socket))?;
        let container = Container { docker: &docker, project: &own.project, name: "postgres" };
        let endpoints = Endpoints { server: server_port.try_into()?, pooler: Some(pooler_port.try_into()?), container: Some(container), ..server.endpoints };
        let former = sqlx::query_scalar::<_, String>("SHOW log_disconnections").fetch_one(&client).await?;
        let wanted = with(&third, &[("log_disconnections", if former == "on" { "off" } else { "on" }), ("shop.region", line.to_string().as_str())]);
        line.until_killed(Box::pin(Server { endpoints, ..server }.reload(&own.configuration(&wanted)))).await.transpose()?;
        server.reload(&own.configuration(&wanted)).await?;
        assert_eq!(held(&client, &wanted).await?, wanted, "a pooled session after the next run, {line}");
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(())
}

#[tokio::test]
async fn a_database_takes_its_extensions_and_settings_or_stays_as_it_was() -> Result<(), Box<dyn Error>> {
    const HELD: &str = "SELECT extname || ' ' || extversion FROM pg_extension UNION ALL
        SELECT unnest(setconfig) FROM pg_db_role_setting JOIN pg_database d ON d.oid = setdatabase WHERE setrole = 0 AND datname = current_database()";
    let (server, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&server, "tests", &password);
    let versions = |named: &[(&str, Option<&str>)]| named.iter().map(|&(name, version)| (name.to_owned(), version.map(str::to_owned))).collect::<BTreeMap<_, _>>();
    let pinned = versions(&[("citext", Some("1.6")), ("earthdistance", None), ("vector", None)]);
    let settings = stated(&[("Statement_Timeout", "0.5min"), ("search_path", "public, \"Tiles\""), ("hnsw.ef_search", "80"), ("temp_file_limit", "15MB")]);
    let applied = DatabaseSpec { extensions: &pinned, settings: &settings, ..declared.spec() };
    declared.reconcile(applied).await?;
    assert_eq!(declared.plan(applied).await?, ServerPlan::default(), "a plan of what was applied");
    let read = "SELECT current_setting('statement_timeout'), current_setting('search_path'), current_setting('hnsw.ef_search'), current_setting('temp_file_limit'),
                       (SELECT extversion FROM pg_extension WHERE extname = 'citext'), cube_dim(ll_to_earth(35, 51))";
    let mut app = login(server.port, &declared.name, &password, &declared.name).await?;
    let seen = sqlx::query_as::<_, (String, String, String, String, String, i32)>(read).fetch_one(&mut app).await?;
    let expected = ("30s", "public, \"Tiles\"", "80", "15MB", "1.6", 3);
    assert_eq!((seen.0.as_str(), seen.1.as_str(), seen.2.as_str(), seen.3.as_str(), seen.4.as_str(), seen.5), expected, "what the app reads, with an extension that needs another");

    let before = lines(&mut app, HELD).await?;
    let changed = |name, value| with(&settings, &[(name, value)]);
    for (name, extensions, parameters) in [
        ("absent", versions(&[("absent", None)]), settings.clone()),
        ("citext", versions(&[("citext", Some("0.1"))]), settings.clone()),
        ("transaction_isolation", pinned.clone(), changed("transaction_isolation", "serializable")),
        ("hnsw.ef_search", pinned.clone(), changed("hnsw.ef_search", "many")),
    ] {
        let refused = declared.reconcile(DatabaseSpec { extensions: &extensions, settings: &parameters, ..applied }).await;
        assert!(matches!(&refused, Err(failure) if Report::new(failure).to_string().contains(name)), "{refused:?} for {name}");
        assert_eq!(lines(&mut app, HELD).await?, before, "after refusing {name}");
    }

    let released = DatabaseSpec { extensions: &versions(&[("citext", None)]), ..declared.spec() };
    declared.reconcile(released).await?;
    let current = "SELECT name || ' ' || default_version FROM pg_available_extensions WHERE name IN ('citext', 'cube', 'earthdistance', 'plpgsql', 'vector')";
    let newest = lines(&mut app, current).await?;
    assert_eq!(lines(&mut app, HELD).await?, newest, "an unpinned extension moves to its default version and no undeclared one is dropped");
    Ok(declared.dropped().await?)
}

// --- [CAPACITY]

#[tokio::test]
async fn a_full_server_serves_each_role_its_share_and_its_samples_name_who_waits() -> Result<(), Box<dyn Error>> {
    #[derive(Deserialize)]
    struct Sample {
        pools: Vec<Pool>,
    }
    #[derive(Deserialize)]
    struct Pool {
        database: String,
        user: String,
        clients: [u64; 2],
    }
    let own = Own::start("host-capacity", ServiceEngine::Postgres.image(), &stated(&[("max_connections", "30")])).await?;
    let ([direct, pooled], server) = (own.ports, own.server());
    let (shop, blog) = (RoleNames::derived("shop"), RoleNames::derived("blog"));
    let bounded = stated(&[("temp_file_limit", "1GB")]);
    let databases = [requested(&shop, &bounded, 2), requested(&blog, &bounded, 0)];
    let logins = [LoginSpec { role: "courier", direct_connections: 1, pooled_clients: [("blog", 3), ("shop", 3)].into() }];
    let applied = own.reconciled(&ServerSpec { databases: &databases, logins: &logins, recorded: const { &BTreeMap::new() } }, PATIENCE).await?;
    assert_eq!(applied, ServerPlan::default(), "a plan of the applied limits");
    let administrator = PgPoolOptions::new().max_connections(1).connect_lazy_with(options(direct, "postgres", &own.password, "shop"));
    sqlx::raw_sql("GRANT CONNECT ON DATABASE blog, shop TO courier").execute(&administrator).await?;

    let limits =
        sqlx::query_as::<_, (String, i32)>("SELECT rolname::text, rolconnlimit FROM pg_roles WHERE rolconnlimit >= 0").fetch_all(&administrator).await?.into_iter().collect::<BTreeMap<_, _>>();
    let admitted = server.endpoints.with_pooler(async |console| {
        let users = sqlx::raw_sql("SHOW USERS").fetch_all(console).await?;
        users.iter().map(|row| Ok((row.try_get("name")?, row.try_get("max_user_connections")?))).collect::<Result<BTreeMap<String, i32>, sqlx::Error>>()
    });
    let admitted = admitted.await?.ok_or("no pooler answered")?;
    let mut sessions = BTreeMap::new();
    for (role, homes) in [("blog", ["blog"; 2]), ("blog_read", ["blog"; 2]), ("courier", ["blog", "shop"]), ("shop", ["shop"; 2]), ("shop_read", ["shop"; 2])] {
        let (&total, &through) = limits.get(role).zip(admitted.get(role)).ok_or_else(|| format!("no limits of {role}"))?;
        let (mut transactions, mut others) = (Vec::new(), Vec::new());
        for home in homes.iter().cycle().take(usize::try_from(through)?) {
            let mut client = login(pooled, role, &own.password, home).await?;
            timeout(PATIENCE, sqlx::raw_sql("BEGIN").execute(&mut client)).await.map_err(|_elapsed| format!("PgBouncer opened fewer than {through} connections of {role}"))??;
            transactions.push(client);
        }
        for home in homes.iter().cycle().take(usize::try_from(total - through)?) {
            others.push(login(direct, role, &own.password, home).await?);
        }
        let [home, _] = homes;
        assert_eq!(sqlstate(login(direct, role, &own.password, home).await)?.as_deref(), Some("53300"), "a session of {role} past its {total}");
        sessions.insert(role, (transactions, others));
    }

    let (mut transactions, mut others) = sessions.remove("shop").ok_or("no sessions of shop")?;
    let [holder, blocked, ..] = others.as_mut_slice() else { return Err("shop has fewer than two direct sessions".into()) };
    sqlx::raw_sql("CREATE TABLE stock ()").execute(&mut *holder).await?;
    sqlx::raw_sql("BEGIN; LOCK TABLE stock").execute(&mut *holder).await?;
    let mut late = login(pooled, "shop", &own.password, "shop").await?;
    let mut reading = pin!(sqlx::raw_sql("TABLE stock").execute(blocked));
    let mut asking = pin!(sqlx::raw_sql("SELECT 1").execute(&mut late));
    let observing = async {
        until(&administrator, "EXISTS (SELECT FROM pg_locks WHERE NOT granted)").await?;
        let queued = async {
            loop {
                let observed = server.endpoints.with_pooler(async |console| PoolerSample::observe(console).await).await?;
                let Sample { pools } = serde_path_to_error::deserialize::<_, Sample>(serde_json::to_value(observed.ok_or("no pooler answered")?)?)?;
                let waiting = pools.into_iter().filter_map(|Pool { database, user, clients: [_, waiting] }| (waiting > 0).then_some((database, user, waiting))).collect::<Vec<_>>();
                if !waiting.is_empty() {
                    break Ok::<_, Box<dyn Error>>(waiting);
                }
            }
        };
        let queued = timeout(PATIENCE, queued).await.map_err(|_elapsed| "no sample of PgBouncer shows a waiting client")??;
        Ok::<_, Box<dyn Error>>((sample(&own.docker, &own.project.container_name("postgres")).await?, queued))
    };
    let (sampled, queued) = tokio::select! {
        early = &mut reading => return Err(format!("{early:?} from a locked table").into()),
        early = &mut asking => return Err(format!("{early:?} through a full pool").into()),
        observed = observing => observed?,
    };
    assert_eq!(queued, [("shop".to_owned(), "shop".to_owned(), 1)], "clients that wait for PgBouncer");
    let locked = sampled.clients().filter(|backends| backends.wait_event_type == "Lock").map(|backends| (backends.database.as_str(), backends.role.as_deref(), backends.count));
    assert_eq!(locked.collect::<Vec<_>>(), [("shop", Some("shop"), 1)], "sessions that wait for a lock");
    assert_eq!(sampled.oldest_lock_wait.map(|wait| (wait.blocking_backends, wait.prepared_blocker)), Some((1, false)), "who blocks the oldest of them");

    sqlx::raw_sql("ROLLBACK").execute(holder).await?;
    sqlx::raw_sql("ROLLBACK").execute(transactions.last_mut().ok_or("no pooled transaction of shop")?).await?;
    let (read, asked) = timeout(PATIENCE, join(reading, asking)).await.map_err(|_elapsed| "a freed lock or connection reached nobody")?;
    read.and(asked)?;
    Ok(())
}
