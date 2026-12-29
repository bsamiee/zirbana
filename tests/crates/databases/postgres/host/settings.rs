use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use futures::future::join3;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::{Docker, Host};
use zirbana_faults::{Fault, Line, sweep, wire};
use zirbana_postgres::databases::{LiveState, ServerPlan};
use zirbana_postgres::docker::{Configuration, Container, sample};
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::pgbouncer::{PoolerLimits, PoolerSample};
use zirbana_postgres::roles::{IssuedLogin, LoginSpec, RoleChange};
use zirbana_postgres::statistics::ServerSample;
use zirbana_postgres::{DatabaseChange, DatabaseSpec, Demand, Hosting, PostgresError, Server, ServerSpec};
use zirbana_postgres_tests::{OwnServer, PASSWORD, SharedServer, image, login, options, sqlstate, unique, until};

use super::declared::{Declared, changes};

// --- [VALUES] --------------------------------------------------------------------------

const PATIENCE: Duration = Duration::from_secs(30);

// --- [FIXTURES] ------------------------------------------------------------------------

async fn reconciled(own: &OwnServer, spec: &ServerSpec<'_>, drain: Duration) -> Result<[ServerPlan; 2], PostgresError> {
    let server = Server { drain, ..own.server() };
    let roles = spec.databases.iter().flat_map(|database| database.roles.iter()).chain(spec.logins.iter().map(|login| login.role));
    let spec = ServerSpec { credentials: &roles.map(|role| (role.to_owned(), &own.password)).collect(), ..*spec };
    let before = changes(&server, &spec).await?;
    server.reconcile(&spec).await?;
    Ok([before, changes(&server, &spec).await?])
}

async fn serves(own: &OwnServer, wanted: &BTreeMap<String, String>, when: &str) -> Result<(), Box<dyn Error>> {
    let read = "SELECT name, current_setting(name) FROM unnest($1::text[]) given(name)";
    for port in own.ports {
        let mut session = own.login(port, "postgres", "postgres").await?;
        let held = sqlx::query_as::<_, (String, String)>(read).bind(wanted.keys().cloned().collect::<Vec<_>>()).fetch_all(&mut session).await?;
        assert_eq!(held.into_iter().collect::<BTreeMap<_, _>>(), *wanted, "a session through port {port} {when}");
    }
    Ok(())
}

fn requested<'held>(roles: &'held RoleNames, settings: &'held BTreeMap<String, String>, replicas: usize) -> DatabaseSpec<'held> {
    DatabaseSpec { name: &roles.writer, roles, extensions: const { &BTreeMap::new() }, settings, schema: None, demand: Demand { replicas, ..Demand::default() }, .. }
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
    let own = OwnServer::start(image("postgres")?, &first).await?;
    serves(&own, &with(&first, &[("shared_buffers", "256MB")]), "of the first start, with a quarter of the memory").await?;
    settings_hold_or_the_former_ones_stay(&own).await?;
    a_new_value_reaches_pooled_clients_between_transactions(&own).await?;
    a_drain_goes_on_after_its_console_is_lost(&own).await?;
    each_role_gets_its_share_and_samples_name_who_waits(&own).await
}

async fn settings_hold_or_the_former_ones_stay(own: &OwnServer) -> Result<(), Box<dyn Error>> {
    let (server, mut session) = (own.server(), own.login(own.ports[0], "postgres", "postgres").await?);
    let second = stated(&[("log_disconnections", "on"), ("log_statement", "ddl"), ("max_connections", "40"), ("shop.region", "us")]);
    let former = own.configuration(&second);
    Box::pin(server.run(&Configuration { memory: former.memory.and_then(|bytes| bytes.checked_add(1 << 26)), ..former })).await?;
    serves(own, &with(&second, &[("log_min_duration_statement", "-1"), ("shared_buffers", "256MB")]), "after a reload, where a withdrawn setting returns to its default").await?;
    session.ping().await.map_err(|ended| format!("a reload ended an open session: {ended}"))?;

    let mut pooled = own.login(own.ports[1], "postgres", "postgres").await?;
    let served = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&mut pooled).await?;
    for logged in ["mod", "ddl"] {
        Box::pin(server.run(&own.configuration(&with(&second, &[("log_statement", logged)])))).await?;
    }
    assert_eq!(sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&mut pooled).await?, served, "PgBouncer dropped a session that takes the new setting by itself");

    sqlx::raw_sql("ALTER SYSTEM SET work_mem = '5MB'").execute(&mut session).await?;
    let foreign = Box::pin(Server { system: Some(1), ..server }.run(&own.configuration(&second))).await;
    assert!(matches!(foreign, Err(PostgresError::ClusterMismatch { expected: 1, .. })), "{foreign:?} from another cluster than the recorded one");
    for (name, value) in [("work_mem", "6MB"), ("block_size", "4096"), ("nonexistent_setting", "on"), ("log_min_duration_statement", "often"), ("max_connections", "many")] {
        let refused = Box::pin(server.run(&own.configuration(&with(&second, &[(name, value)])))).await;
        assert!(matches!(&refused, Err(failure) if Report::new(failure).to_string().contains(name)), "{refused:?} for {name} = {value}");
        serves(own, &second, &format!("after {name} = {value}")).await?;
        let left = server.setting_changes(&own.configuration(&second)).await?;
        assert!(left.loaded && [&left.reload, &left.restart, &left.reconnect].into_iter().all(BTreeSet::is_empty), "{left:?} in the file after {name} = {value}");
    }
    let third = with(&second, &[("max_connections", "60")]);
    Box::pin(server.run(&own.configuration(&third))).await?;
    serves(own, &third, "after a restart").await?;

    let mut open = own.login(own.ports[0], "postgres", "postgres").await?;
    for (changed, reason) in [(&[("shared_preload_libraries", "nope")][..], "nope"), (&[("archive_mode", "on"), ("wal_level", "minimal")], "wal_level")] {
        let refused = Box::pin(server.run(&own.configuration(&with(&third, changed)))).await;
        assert!(matches!(&refused, Err(failure) if Report::new(failure).to_string().contains(reason)), "{refused:?} for {changed:?}");
        open.ping().await.map_err(|ended| format!("{changed:?} was tried by a restart: {ended}"))?;
    }
    own.docker.api().stop_container(&own.project.container_name("postgres"), None).await?;
    let fourth = with(&third, &[("max_locks_per_transaction", "128")]);
    Box::pin(server.run(&own.configuration(&fourth))).await?;
    serves(own, &fourth, "of a server that was stopped").await
}

async fn a_new_value_reaches_pooled_clients_between_transactions(own: &OwnServer) -> Result<(), Box<dyn Error>> {
    let roles = RoleNames::derived("store");
    let limited = async |limit: &str, drain| {
        let settings = stated(&[("statement_timeout", limit), ("temp_file_limit", "1GB")]);
        let [_, left] = reconciled(own, &ServerSpec { databases: &[requested(&roles, &settings, 1)], .. }, drain).await?;
        Ok::<_, PostgresError>(left)
    };
    assert_eq!(limited("1s", PATIENCE).await?, ServerPlan::default(), "a plan of the applied database");
    let mut client = own.login(own.ports[1], "store", "store").await?;
    sqlx::raw_sql("BEGIN").execute(&mut client).await?;
    let undrained = limited("2s", Duration::from_millis(100)).await?;
    assert!(matches!(undrained.databases.values().flatten().collect::<Vec<_>>().as_slice(), [DatabaseChange::Configure { .. }]), "{undrained:?} while a pooled transaction keeps the former value");
    sqlx::raw_sql("COMMIT").execute(&mut client).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SHOW statement_timeout").fetch_one(&mut client).await?, "2s", "the next transaction of the same client");
    assert_eq!(limited("2s", PATIENCE).await?, ServerPlan::default(), "a plan after the drain");
    client.close().await?;
    Ok(own.server().drop_databases(&ServerSpec { recorded: &[("store".to_owned(), roles)], .. }).await?)
}

async fn a_drain_goes_on_after_its_console_is_lost(own: &OwnServer) -> Result<(), Box<dyn Error>> {
    let pooled = own.ports[1];
    let mut client = own.login(own.ports[1], "postgres", "postgres").await?;
    sqlx::raw_sql("BEGIN").execute(&mut client).await?;
    let line = Arc::new(Line::new(Fault::Unanswered, 2));
    let (port, _console) = wire::postgres(format!("127.0.0.1:{pooled}"), &line).await?;
    let server = own.server();
    let hosting = Hosting::SelfHosted { pooler: Some(port.try_into()?), former_administrator: None, container: server.hosting.container() };
    let server = Server { hosting, ..server };
    let releasing = async {
        line.intercepted_request().await;
        sqlx::raw_sql("COMMIT").execute(&mut client).await
    };
    let (drained, released) = tokio::join!(server.reconnect_pooler(None, PATIENCE), releasing);
    released?;
    assert!(drained?, "PgBouncer closed its former sessions, and the wait for that ended with a lost answer");
    Ok(client.close().await?)
}

async fn each_role_gets_its_share_and_samples_name_who_waits(own: &OwnServer) -> Result<(), Box<dyn Error>> {
    const COURIER: &str = "côté $1";
    let ([direct, pooled], server) = (own.ports, own.server());
    let (shop, blog, bounded) = (RoleNames::derived("shop"), RoleNames::derived("blog"), stated(&[("temp_file_limit", "1GB")]));
    let databases = [requested(&shop, &bounded, 2), requested(&blog, &bounded, 0)];
    let logins = [LoginSpec { role: COURIER, direct_connections: 1, pooled_clients: [("blog", 3), ("shop", 3)].into() }];
    let spec = ServerSpec { databases: &databases, logins: &logins, .. };
    let [planned, left] = reconciled(own, &spec, PATIENCE).await?;
    assert_eq!(left, ServerPlan::default(), "a plan of the applied limits");
    let limits = planned.pooler_limits.ok_or("a plan without limits of PgBouncer")?;
    let database = &shop.writer;
    let actual = server.database_copies(&[database]).await?.get(database).ok_or("missing shop")?.identity.system;
    let other = Server { system: Some(actual ^ 1), ..server };
    let increase = ServerPlan { pooler_limits: Some(PoolerLimits { clients: limits.clients + 1, ..limits.clone() }), ..ServerPlan::default() };
    let refused = Box::pin(other.apply::<PostgresError>(&spec, &increase, async |_, _| Ok(()), async |_, _| ())).await;
    assert_matches!(refused.as_slice(), [PostgresError::ClusterMismatch { found, .. }] if *found == actual);
    let (after, _) = server.observe(&spec).await?;
    assert_eq!(after.pooler.map(|pool| pool.clients), Some(limits.clients), "the cluster mismatch must leave the live client limit untouched");
    let preview = LiveState { open_files: server.direct().pooler_capacity(), pooler: None, ..after };
    assert_eq!(spec.plan(&preview, server.concurrency).0.pooler_limits.as_ref(), Some(&limits), "an unpublished pooler needs the full set of limits");
    let replacement = unique("replacement").replace('-', "_");
    server.issue(&IssuedLogin { user: &replacement, principal: database, password: &own.password, database, .. }).await?;
    own.login(pooled, &replacement, database).await?.close().await?;
    server.direct().remove_login(&replacement).await?;
    let assigned = async || {
        let (live, _) = server.observe(&spec).await?;
        Ok::<_, Box<dyn Error>>(live.pooler.ok_or("no pooler answered")?.users.get(&replacement).copied())
    };
    let orphaned = assigned().await?;
    server.remove_login(&replacement).await?;
    assert_eq!([orphaned, assigned().await?], [limits.users.get(database).copied(), None], "the orphan loses its pool only when PgBouncer is reachable");
    assert_eq!(sqlstate(own.login(pooled, &replacement, database).await)?.as_deref(), Some("08P01"), "the former login through PgBouncer");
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
            let mut client = own.login(port, role, home).await?;
            timeout(PATIENCE, sqlx::raw_sql(statement).execute(&mut client)).await.map_err(|_elapsed| format!("{role} waits for connection {index} of its {total}, {through} through PgBouncer"))??;
            held.push(client);
        }
        assert_eq!(sqlstate(own.login(direct, role, homes[0]).await)?.as_deref(), Some("53300"), "a session of {role} past its {total}");
        sessions.insert(role.as_str(), held);
    }
    assert_eq!(sessions.keys().copied().collect::<Vec<_>>(), ["blog", "blog_read", COURIER, "shop", "shop_read"], "roles with a share");

    let mut held = sessions.remove("shop").ok_or("no sessions of shop")?;
    let [freed, .., holder, blocked] = held.as_mut_slice() else { return Err("shop has fewer than three sessions".into()) };
    sqlx::raw_sql("CREATE TABLE stock ()").execute(&mut *holder).await?;
    sqlx::raw_sql("BEGIN; LOCK TABLE stock").execute(&mut *holder).await?;
    let mut late = own.login(pooled, "shop", "shop").await?;
    let reading = async { Ok::<_, Box<dyn Error>>(sqlx::raw_sql("TABLE stock").execute(blocked).await?) };
    let asking = async { Ok::<_, Box<dyn Error>>(sqlx::raw_sql("SELECT 1").execute(&mut late).await?) };
    let watching = async {
        until(&administrator, "EXISTS (SELECT FROM pg_locks WHERE clock_timestamp() - waitstart > current_setting('deadlock_timeout')::interval)").await?;
        let queued = loop {
            let observed = server.with_pooler(async |console| PoolerSample::observe(console).await).await?;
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
    for client in held {
        client.close().await?;
    }
    until(&administrator, "(SELECT count(*) FROM pg_stat_activity WHERE usename = 'shop') < (SELECT rolconnlimit FROM pg_roles WHERE rolname = 'shop')").await?;
    let changed = SecretString::from(unique("changed"));
    let credentials = shop.iter().chain(blog.iter()).chain([COURIER]).map(|role| (role.to_owned(), &changed)).collect();
    server.reconcile(&ServerSpec { credentials: &credentials, ..spec }).await?;
    own.server().verify_login("shop", &changed, "shop").await?;
    let logged = own.docker.tail_logs(&own.project.container_name("postgres"), 10_000, Limits { .. }).await?;
    assert!(["CREATE ROLE", "ALTER ROLE"].iter().all(|statement| logged.contains(statement)), "a server that logs each definition");
    assert!([&own.password, &changed].iter().all(|password| !logged.contains(password.expose_secret())), "the log holds a password of a login that was made or changed");
    Ok(())
}

// --- [DATABASE]

#[tokio::test]
async fn a_database_takes_its_extensions_and_settings_or_stays_as_it_was() -> Result<(), Box<dyn Error>> {
    const HELD: &str = "SELECT extname || ' ' || extversion FROM pg_extension UNION ALL
        SELECT unnest(setconfig) FROM pg_db_role_setting JOIN pg_database d ON d.oid = setdatabase WHERE setrole = 0 AND datname = current_database()";
    let (server, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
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
    let own = OwnServer::start(image("postgres")?, &first).await?;
    let (Host::Socket(api) | Host::VirtualMachine(api)) = own.docker.host() else { return Err("Docker has no local socket".into()) };
    let ([direct, pooled], server) = (own.ports, own.server());
    let swept = sweep(Fault::KilledAfter, 1, async |line| {
        let folder = TempDir::new_in("/tmp")?;
        let socket = folder.path().join("docker.sock");
        let _api = wire::http(&socket, api, line, |method, _| !method.is_safe())?;
        let (server_port, _server) = wire::postgres(format!("127.0.0.1:{direct}"), line).await?;
        let (pooler_port, _pooler) = wire::postgres(format!("127.0.0.1:{pooled}"), line).await?;
        let docker = Docker::connect(Host::socket(&socket))?;
        let container = Container { docker: &docker, project: &own.project, name: "postgres" };
        let administrator = zirbana_postgres::Connection { port: server_port.try_into()?, ..server.administrator };
        let hosting = Hosting::SelfHosted { pooler: Some(pooler_port.try_into()?), former_administrator: None, container: Some(container) };
        server.reload(&own.configuration(&first)).await?;
        serves(&own, &first, "before the cut").await?;
        let wanted = stated(&[("log_disconnections", "on"), ("shop.region", "us")]);
        line.until_killed(Box::pin(Server { administrator, hosting, ..server }.reload(&own.configuration(&wanted)))).await.transpose()?;
        server.reload(&own.configuration(&wanted)).await?;
        serves(&own, &wanted, &format!("after the next run, {line}")).await
    });
    Ok(swept.await.map(drop).map_err(|broken| broken.to_string())?)
}
