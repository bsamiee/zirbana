use core::assert_matches;
use core::error::Error;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;
use std::net::TcpListener;

use futures::future::join3;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tokio::time::timeout;
use zirbana::app::source::ImageDigest;
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::{Docker, DockerError, Host, Project};
use zirbana_faults::{Fault, sweep, wire};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::databases::{LiveState, ServerPlan};
use zirbana_postgres::docker::{Configuration, Container, sample};
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::pgbouncer::{PoolerLimits, PoolerSample};
use zirbana_postgres::roles::{LoginSpec, RoleChange};
use zirbana_postgres::statistics::ServerSample;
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

pub(crate) struct Own {
    pub(crate) ports: [NonZero<u16>; 2],
    docker: Docker,
    project: Project,
    image: PinnedImage,
    password: SecretString,
}

impl Own {
    pub(crate) async fn start(purpose: &str, image: &ImageDigest, settings: &BTreeMap<String, String>) -> Result<Self, Box<dyn Error>> {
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

    #[cfg(target_os = "linux")]
    pub(crate) fn container(&self) -> String { self.project.container_name("postgres") }

    pub(crate) const fn server(&self) -> Server<'_> {
        let [server, pooler] = self.ports;
        let container = Container { docker: &self.docker, project: &self.project, name: "postgres" };
        Server { endpoints: Endpoints { server, pooler: Some(pooler), password: &self.password, container: Some(container), .. }, owner: "tests", concurrency: const { NonZero::new(2).unwrap() }, .. }
    }

    pub(crate) fn configuration(&self, settings: &BTreeMap<String, String>) -> Configuration { Configuration { image: self.image.clone(), settings: settings.clone(), memory: Some(MEMORY) } }

    pub(crate) async fn login(&self, port: NonZero<u16>, database: &str) -> Result<PgConnection, sqlx::Error> { self.connected(port, "postgres", database).await }

    async fn connected(&self, port: NonZero<u16>, role: &str, database: &str) -> Result<PgConnection, sqlx::Error> { login(port, role, &self.password, database).await }

    async fn reconciled(&self, spec: &ServerSpec<'_>, drain: Duration) -> Result<[ServerPlan; 2], PostgresError> {
        let server = Server { drain, ..self.server() };
        let roles = spec.databases.iter().flat_map(|database| database.roles.iter()).chain(spec.logins.iter().map(|login| login.role));
        let credentials = roles.map(|role| (role.to_owned(), &self.password)).collect();
        let planned = async || {
            let (observed, unread) = server.observe(spec, &credentials).await?;
            let (plan, failures) = server.plan(spec, &observed, unread).await;
            failures.into_values().next().map_or(Ok(plan), Err)
        };
        let before = planned().await?;
        server.reconcile(spec, &credentials).await?;
        Ok([before, planned().await?])
    }

    async fn serves(&self, wanted: &BTreeMap<String, String>, when: &str) -> Result<(), Box<dyn Error>> {
        let read = "SELECT name, current_setting(name) FROM unnest($1::text[]) given(name)";
        for port in self.ports {
            let mut session = self.login(port, "postgres").await?;
            let held = sqlx::query_as::<_, (String, String)>(read).bind(wanted.keys().cloned().collect::<Vec<_>>()).fetch_all(&mut session).await?;
            assert_eq!(held.into_iter().collect::<BTreeMap<_, _>>(), *wanted, "a session through port {port} {when}");
        }
        Ok(())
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

pub(super) fn stated(settings: &[(&str, &str)]) -> BTreeMap<String, String> { with(&BTreeMap::new(), settings) }

async fn lines(connection: &mut PgConnection, statement: &'static str) -> Result<BTreeSet<String>, sqlx::Error> { Ok(sqlx::query_scalar(statement).fetch_all(connection).await?.into_iter().collect()) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SERVER]

#[tokio::test]
async fn a_server_keeps_its_former_settings_until_new_ones_hold_and_serves_each_role_its_share() -> Result<(), Box<dyn Error>> {
    let first = stated(&[("log_disconnections", "off"), ("log_line_prefix", "it's \\ 5\n"), ("log_min_duration_statement", "500ms"), ("max_connections", "40"), ("shop.region", "eu")]);
    let own = Own::start("host-settings", ServiceEngine::Postgres.image(), &first).await?;
    own.serves(&with(&first, &[("shared_buffers", "256MB")]), "of the first start, with a quarter of the memory").await?;
    settings_hold_or_the_former_ones_stay(&own).await?;
    a_new_value_reaches_pooled_clients_between_transactions(&own).await?;
    each_role_gets_its_share_and_samples_name_who_waits(&own).await
}

async fn settings_hold_or_the_former_ones_stay(own: &Own) -> Result<(), Box<dyn Error>> {
    let (server, mut session) = (own.server(), own.login(own.ports[0], "postgres").await?);
    let second = stated(&[("log_disconnections", "on"), ("log_statement", "ddl"), ("max_connections", "40"), ("shop.region", "us")]);
    Box::pin(server.run(&Configuration { memory: NonZero::new(MEMORY.get() + (1 << 26)), ..own.configuration(&second) })).await?;
    own.serves(&with(&second, &[("log_min_duration_statement", "-1"), ("shared_buffers", "256MB")]), "after a reload, where a withdrawn setting returns to its default").await?;
    session.ping().await.map_err(|ended| format!("a reload ended an open session: {ended}"))?;

    sqlx::raw_sql("ALTER SYSTEM SET work_mem = '5MB'").execute(&mut session).await?;
    let foreign = Box::pin(Server { system: Some(1), ..server }.run(&own.configuration(&second))).await;
    assert!(matches!(foreign, Err(PostgresError::ClusterMismatch { expected: 1, .. })), "{foreign:?} from another cluster than the recorded one");
    for (name, value) in [("work_mem", "6MB"), ("block_size", "4096"), ("nonexistent_setting", "on"), ("log_min_duration_statement", "often"), ("max_connections", "many")] {
        let refused = Box::pin(server.run(&own.configuration(&with(&second, &[(name, value)])))).await;
        assert!(matches!(&refused, Err(failure) if Report::new(failure).to_string().contains(name)), "{refused:?} for {name} = {value}");
        own.serves(&second, &format!("after {name} = {value}")).await?;
        let left = server.setting_changes(&own.configuration(&second)).await?;
        assert!(left.loaded && [&left.reload, &left.restart, &left.reconnect].into_iter().all(BTreeSet::is_empty), "{left:?} in the file after {name} = {value}");
    }
    let third = with(&second, &[("max_connections", "60")]);
    Box::pin(server.run(&own.configuration(&third))).await?;
    own.serves(&third, "after a restart").await?;

    let mut open = own.login(own.ports[0], "postgres").await?;
    for (changed, reason) in [(&[("shared_preload_libraries", "nope")][..], "nope"), (&[("archive_mode", "on"), ("wal_level", "minimal")], "wal_level")] {
        let refused = Box::pin(server.run(&own.configuration(&with(&third, changed)))).await;
        assert!(matches!(&refused, Err(failure) if Report::new(failure).to_string().contains(reason)), "{refused:?} for {changed:?}");
        open.ping().await.map_err(|ended| format!("{changed:?} was tried by a restart: {ended}"))?;
    }
    own.docker.api().stop_container(&own.project.container_name("postgres"), None).await?;
    let fourth = with(&third, &[("max_locks_per_transaction", "128")]);
    Box::pin(server.run(&own.configuration(&fourth))).await?;
    own.serves(&fourth, "of a server that was stopped").await
}

async fn a_new_value_reaches_pooled_clients_between_transactions(own: &Own) -> Result<(), Box<dyn Error>> {
    let roles = RoleNames::derived("store");
    let limited = async |limit: &str, drain| {
        let settings = stated(&[("statement_timeout", limit), ("temp_file_limit", "1GB")]);
        let [_, left] = own.reconciled(&ServerSpec { databases: &[requested(&roles, &settings, 1)], logins: &[], recorded: &[], .. }, drain).await?;
        Ok::<_, PostgresError>(left)
    };
    assert_eq!(limited("1s", PATIENCE).await?, ServerPlan::default(), "a plan of the applied database");
    let mut client = own.connected(own.ports[1], "store", "store").await?;
    sqlx::raw_sql("BEGIN").execute(&mut client).await?;
    let undrained = limited("2s", Duration::from_millis(100)).await?;
    assert!(matches!(undrained.databases.values().flatten().collect::<Vec<_>>().as_slice(), [DatabaseChange::Configure { .. }]), "{undrained:?} while a pooled transaction keeps the former value");
    sqlx::raw_sql("COMMIT").execute(&mut client).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SHOW statement_timeout").fetch_one(&mut client).await?, "2s", "the next transaction of the same client");
    assert_eq!(limited("2s", PATIENCE).await?, ServerPlan::default(), "a plan after the drain");
    client.close().await?;
    Ok(own.server().drop_database("store", &roles).await?)
}

async fn each_role_gets_its_share_and_samples_name_who_waits(own: &Own) -> Result<(), Box<dyn Error>> {
    const COURIER: &str = "côté $1";
    let ([direct, pooled], server) = (own.ports, own.server());
    let (shop, blog, bounded) = (RoleNames::derived("shop"), RoleNames::derived("blog"), stated(&[("temp_file_limit", "1GB")]));
    let databases = [requested(&shop, &bounded, 2), requested(&blog, &bounded, 0)];
    let logins = [LoginSpec { role: COURIER, direct_connections: 1, pooled_clients: [("blog", 3), ("shop", 3)].into() }];
    let spec = ServerSpec { databases: &databases, logins: &logins, recorded: &[], .. };
    let [planned, left] = own.reconciled(&spec, PATIENCE).await?;
    assert_eq!(left, ServerPlan::default(), "a plan of the applied limits");
    let limits = planned.pooler_limits.ok_or("a plan without limits of PgBouncer")?;
    let database = &shop.writer;
    let actual = server.database_copies(&[database]).await?.get(database).ok_or("missing shop")?.identity.system;
    let other = Server { system: Some(actual ^ 1), ..server };
    let increase = ServerPlan { pooler_limits: Some(PoolerLimits { clients: limits.clients + 1, ..limits.clone() }), ..ServerPlan::default() };
    let refused = Box::pin(other.apply::<PostgresError>(&increase, &BTreeSet::new(), &|_| None, async |_, _| Ok(()), async |_, _| ())).await;
    assert_matches!(refused.as_slice(), [PostgresError::ClusterMismatch { found, .. }] if *found == actual);
    let (after, _) = server.observe(&spec, &BTreeMap::new()).await?;
    assert_eq!(after.pooler.map(|pool| pool.clients), Some(limits.clients), "the cluster mismatch must leave the live client limit untouched");
    let unpublished = Server { endpoints: Endpoints { pooler: None, ..server.endpoints }, ..server };
    let preview = LiveState { open_files: unpublished.pooler_capacity(), pooler: None, ..after };
    assert_eq!(spec.plan(&preview, server.concurrency).0.pooler_limits.as_ref(), Some(&limits), "an unpublished pooler needs the full set of limits");
    let unit = own.project.container_name("postgres-pgbouncer");
    let configuration = async || own.docker.read_file(&own.project.namespace, &unit, "/etc/pgbouncer/limits.ini", Limits { .. }).await;
    let initial = configuration().await?.ok_or("no PgBouncer limits file")?;
    let replacement = unique("replacement").replace('-', "_");
    server.issue_login(database, database, &replacement, &own.password).await?;
    own.connected(pooled, &replacement, database).await?.close().await?;
    unpublished.remove_login(&replacement).await?;
    let assigned = async || {
        let (live, _) = server.observe(&spec, &BTreeMap::new()).await?;
        Ok::<_, Box<dyn Error>>(live.pooler.ok_or("no pooler answered")?.users.get(&replacement).copied())
    };
    let orphaned = assigned().await?;
    server.remove_login(&replacement).await?;
    assert_eq!([orphaned, assigned().await?], [limits.users.get(database).copied(), None], "the orphan loses its pool only when PgBouncer is reachable");
    assert_eq!(configuration().await?.as_ref(), Some(&initial), "the persisted limits after removing the orphan");
    assert_eq!(sqlstate(own.connected(pooled, &replacement, database).await)?.as_deref(), Some("08P01"), "the former login through PgBouncer");
    let administrator = PgPoolOptions::new().max_connections(1).connect_lazy_with(options(direct, "postgres", &own.password, "shop"));
    sqlx::raw_sql(AssertSqlSafe(format!("GRANT CONNECT ON DATABASE blog, shop TO \"{COURIER}\""))).execute(&administrator).await?;

    let users = limits.users;
    let mut sessions = BTreeMap::new();
    let roles = planned.roles.iter().flat_map(|(role, changes)| changes.iter().filter_map(move |change| if let RoleChange::LimitConnections(limit) = change { Some((role, limit)) } else { None }));
    for (role, connections) in roles {
        let (total, through) = (usize::try_from(*connections)?, usize::try_from(users.get(role).ok_or("a role PgBouncer does not limit")?.connections)?);
        let homes = if role == COURIER { ["blog", "shop"] } else { [role.trim_end_matches("_read"); 2] };
        let mut held = Vec::with_capacity(total);
        for (index, home) in homes.iter().cycle().take(total).enumerate() {
            let (port, statement) = if index < through { (pooled, "BEGIN") } else { (direct, "SELECT 1") };
            let mut client = own.connected(port, role, home).await?;
            timeout(PATIENCE, sqlx::raw_sql(statement).execute(&mut client)).await.map_err(|_elapsed| format!("{role} waits for connection {index} of its {total}, {through} through PgBouncer"))??;
            held.push(client);
        }
        assert_eq!(sqlstate(own.connected(direct, role, homes[0]).await)?.as_deref(), Some("53300"), "a session of {role} past its {total}");
        sessions.insert(role.as_str(), held);
    }
    assert_eq!(sessions.keys().copied().collect::<Vec<_>>(), ["blog", "blog_read", COURIER, "shop", "shop_read"], "roles with a share");

    let mut held = sessions.remove("shop").ok_or("no sessions of shop")?;
    let [freed, .., holder, blocked] = held.as_mut_slice() else { return Err("shop has fewer than three sessions".into()) };
    sqlx::raw_sql("CREATE TABLE stock ()").execute(&mut *holder).await?;
    sqlx::raw_sql("BEGIN; LOCK TABLE stock").execute(&mut *holder).await?;
    let mut late = own.connected(pooled, "shop", "shop").await?;
    let reading = async { Ok::<_, Box<dyn Error>>(sqlx::raw_sql("TABLE stock").execute(blocked).await?) };
    let asking = async { Ok::<_, Box<dyn Error>>(sqlx::raw_sql("SELECT 1").execute(&mut late).await?) };
    let watching = async {
        until(&administrator, "EXISTS (SELECT FROM pg_locks WHERE clock_timestamp() - waitstart > current_setting('deadlock_timeout')::interval)").await?;
        let queued = loop {
            let observed = server.endpoints.with_pooler(async |console| PoolerSample::observe(console).await).await?;
            let pools = observed.ok_or("no pooler answered")?.pools.into_iter();
            let waiting = pools.filter(|pool| pool.waiting_clients > 0).map(|pool| (pool.database, pool.user, pool.waiting_clients)).collect::<Vec<_>>();
            if !waiting.is_empty() {
                break waiting;
            }
        };
        let sampled = sample::<ServerSample>(&own.docker, &own.project.container_name("postgres")).await?;
        sqlx::raw_sql("ROLLBACK").execute(holder).await?;
        sqlx::raw_sql("ROLLBACK").execute(freed).await?;
        Ok::<_, Box<dyn Error>>((sampled, queued))
    };
    let watched = timeout(PATIENCE, join3(reading, asking, watching));
    let (read, asked, watched) = watched.await.map_err(|_elapsed| "no sample shows who waits, or a freed lock or connection reached nobody")?;
    let (sampled, queued) = watched?;
    read.and(asked)?;
    assert_eq!(queued, [("shop".to_owned(), "shop".to_owned(), 1)], "clients that wait for PgBouncer");
    let locked = sampled.clients().filter(|backends| backends.wait_event_type == "Lock").map(|backends| (backends.database.as_str(), backends.role.as_deref(), backends.count));
    assert_eq!(locked.collect::<Vec<_>>(), [("shop", Some("shop"), 1)], "sessions that wait for a lock");
    assert_eq!(sampled.oldest_lock_wait.map(|wait| (wait.blockers, wait.has_prepared_blocker)), Some((1, false)), "who blocks the oldest of them");
    let logged = own.docker.tail_logs(&own.project.container_name("postgres"), 10_000, Limits { .. }).await?;
    assert!(logged.contains("CREATE ROLE") && !logged.contains(own.password.expose_secret()), "a server that logs each definition logs a password");
    Ok(())
}

// --- [DATABASE]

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
    let mut app = login(server.port, &declared.name, &password, &declared.name).await?;
    let read = "SELECT concat_ws(' | ', current_setting('statement_timeout'), current_setting('search_path'), current_setting('hnsw.ef_search'), current_setting('temp_file_limit'),
                       (SELECT extversion FROM pg_extension WHERE extname = 'citext'), cube_dim(ll_to_earth(35, 51)))";
    let seen = sqlx::query_scalar::<_, String>(read).fetch_one(&mut app).await?;
    assert_eq!(seen, "30s | public, \"Tiles\" | 80 | 15MB | 1.6 | 3", "what the app reads, with an extension that needs another");

    let before = lines(&mut app, HELD).await?;
    for (name, version, value) in [("absent", None, None), ("citext", Some("0.1"), None), ("transaction_isolation", None, Some("serializable")), ("hnsw.ef_search", None, Some("many"))] {
        let extensions = if value.is_none() { versions(&[(name, version)]) } else { pinned.clone() };
        let changed = value.map_or_else(|| settings.clone(), |value| with(&settings, &[(name, value)]));
        let refused = declared.reconcile(DatabaseSpec { extensions: &extensions, settings: &changed, ..applied }).await;
        assert!(matches!(&refused, Err(failure) if Report::new(failure).to_string().contains(name)), "{refused:?} for {name}");
        assert_eq!(lines(&mut app, HELD).await?, before, "after refusing {name}");
    }

    declared.reconcile(DatabaseSpec { extensions: &versions(&[("citext", None)]), ..declared.spec() }).await?;
    let current = "SELECT name || ' ' || default_version FROM pg_available_extensions WHERE name IN ('citext', 'cube', 'earthdistance', 'plpgsql', 'vector')";
    let newest = lines(&mut app, current).await?;
    assert_eq!(lines(&mut app, HELD).await?, newest, "an unpinned extension moves to its default version and no undeclared one is dropped");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_reload_killed_at_any_step_reaches_pooled_sessions_with_the_next_run() -> Result<(), Box<dyn Error>> {
    let first = stated(&[("log_disconnections", "off"), ("shop.region", "eu")]);
    let own = Own::start("host-reload", ServiceEngine::Postgres.image(), &first).await?;
    let (Host::Socket(api) | Host::VirtualMachine(api)) = own.docker.host() else { return Err("Docker has no local socket".into()) };
    let ([direct, pooled], server) = (own.ports, own.server());
    let swept = sweep(Fault::KilledAfter, 1, async |line| {
        let folder = home()?;
        let socket = folder.path().join("docker.sock");
        let _api = wire::http(&socket, api, line, |method, _| !method.is_safe())?;
        let (server_port, _server) = wire::postgres(format!("127.0.0.1:{direct}"), line).await?;
        let (pooler_port, _pooler) = wire::postgres(format!("127.0.0.1:{pooled}"), line).await?;
        let docker = Docker::connect(Host::socket(&socket))?;
        let container = Container { docker: &docker, project: &own.project, name: "postgres" };
        let endpoints = Endpoints { server: server_port.try_into()?, pooler: Some(pooler_port.try_into()?), container: Some(container), ..server.endpoints };
        server.reload(&own.configuration(&first)).await?;
        own.serves(&first, "before the cut").await?;
        let wanted = stated(&[("log_disconnections", "on"), ("shop.region", "us")]);
        line.until_killed(Box::pin(Server { endpoints, ..server }.reload(&own.configuration(&wanted)))).await.transpose()?;
        server.reload(&own.configuration(&wanted)).await?;
        own.serves(&wanted, &format!("after the next run, {line}")).await
    });
    Ok(swept.await.map(drop).map_err(|broken| broken.to_string())?)
}
