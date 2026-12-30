use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;

use futures::future::join3;
use rcgen::generate_simple_self_signed;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tempfile::TempDir;
use tokio::time::{sleep, timeout};
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::{Docker, Host};
use zirbana_docker_tests::{docker, unique_name};
use zirbana_faults::{Fault, sweep, wire};
use zirbana_postgres::connection::Tls;
use zirbana_postgres::databases::{Applied, DatabaseChanges, UndeclaredSettings};
use zirbana_postgres::docker::{Configuration, Container, ServerTls, sample};
use zirbana_postgres::installation::{POOLER_PORT, PORT, RoleNames};
use zirbana_postgres::pgbouncer::PoolerSample;
use zirbana_postgres::replication::DefaultLimits;
use zirbana_postgres::roles::{LoginSpec, RoleChange};
use zirbana_postgres::statistics::{Sample, ServerSample, WaitEventType};
use zirbana_postgres::{DatabaseSpec, Demand, Hosting, PostgresError, Server, ServerSpec};
use zirbana_postgres_tests::{OwnServer, PASSWORD, SharedServer, image, login, options, sqlstate, unique, until};

use super::declared::{Declared, changes, left, settle};

// --- [VALUES] --------------------------------------------------------------------------

const PATIENCE: Duration = Duration::from_secs(30);

// --- [FIXTURES] ------------------------------------------------------------------------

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

struct DistantClient {
    container: String,
    servers: [String; 2],
}

impl DistantClient {
    fn of(own: &OwnServer) -> Result<Self, Box<dyn Error>> {
        const ADDRESSED: &str = r#"ip address add 198.51.100.7/32 dev eth0
ip route replace "$(ip route | awk '$2 == "dev" { print $1; exit }')" dev eth0 src 198.51.100.7
exec sleep infinity"#;
        let (image, container) = (zirbana_docker_tests::image("postgres_18")?, unique_name("zirbana-distant")?);
        docker(&["run", "--detach", "--init", "--name", &container, "--network", &own.project.network().name, "--cap-add=NET_ADMIN", "--entrypoint=sh", &image, "-ec", ADDRESSED], "")?;
        let servers = [("postgres", PORT), ("postgres-pgbouncer", POOLER_PORT)].try_map(|(name, port)| {
            let unit = own.project.container_name(name);
            docker(&["run", "--rm", "--network", &format!("container:{unit}"), "--cap-add=NET_ADMIN", "--entrypoint=ip", &image, "route", "add", "198.51.100.7/32", "dev", "eth0"], "")?;
            let address = docker(&["container", "inspect", "--format", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", &unit], "")?;
            Ok::<_, io::Error>(format!("host={name} hostaddr={address} port={port} user=postgres sslrootcert=/tmp/authority.pem"))
        });
        Ok(Self { container, servers: servers? })
    }

    fn reaches(&self, password: &SecretString, authority: Option<&str>) -> [bool; 2] {
        const SIGN_IN: &str = r#"cat >/tmp/authority.pem; exec psql -X -c "SELECT 1" "$1""#;
        let (password, mode) = (format!("PGPASSWORD={}", password.expose_secret()), authority.map_or("disable", |_| "verify-full"));
        let reaches =
            |server| docker(&["exec", "--interactive", "--env", &password, &self.container, "sh", "-ec", SIGN_IN, "sh", &format!("{server} sslmode={mode}")], authority.unwrap_or_default()).is_ok();
        self.servers.each_ref().map(reaches)
    }
}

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
    let foreign = Box::pin(server.container().server(Server { system: Some(1), ..*server }).run(&own.configuration(&second))).await;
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

    let DefaultLimits(limits) = sample::<DefaultLimits>(&own.docker, &own.project.container_name("postgres")).await?;
    let workers = limits.get("max_worker_processes").ok_or("no default for max_worker_processes")?.to_string();
    let restated = own.configuration(&with(&third, &[("max_worker_processes", &workers)]));
    let mut kept = own.login(own.ports[0], "postgres", "postgres").await?;
    Box::pin(server.run(&restated)).await?;
    kept.ping().await.map_err(|ended| format!("a limit stated at the value it has ended an open session: {ended}"))?;
    let restarts = [server.setting_changes(&restated).await?.restart, server.setting_changes(&own.configuration(&third)).await?.restart];
    assert_eq!(restarts, [BTreeSet::new(), BTreeSet::from(["max_worker_processes".to_owned()])], "a limit in the file, and one that leaves it");

    let mut open = own.login(own.ports[0], "postgres", "postgres").await?;
    for (changed, reason) in [(&[("shared_preload_libraries", "nope")][..], "nope"), (&[("wal_level", "minimal")], "wal_level"), (&[("archive_mode", "on")], "archive_mode")] {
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
    let credentials = roles.iter().map(|role| (role.to_owned(), &own.password)).collect();
    let limited = async |limit: &str, drain| {
        let settings = stated(&[("statement_timeout", limit), ("temp_file_limit", "1GB")]);
        let (server, databases) = (Server { drain, ..*own.server() }, [requested(&roles, &settings, 1)]);
        let spec = ServerSpec { databases: &databases, credentials: &credentials, .. };
        settle(&server, &spec).await?;
        let plan = changes(&server, &spec).await?;
        let is_settled = plan.is_empty();
        let changes = plan.databases.into_values().map(|database| (database.changes.settings.is_some(), DatabaseChanges { settings: None, ..database.changes } == DatabaseChanges::default()));
        Ok::<_, PostgresError>((is_settled, changes.collect::<Vec<_>>()))
    };
    assert_eq!(limited("1s", PATIENCE).await?, (true, Vec::new()), "a plan of the applied database");
    let mut client = own.login(own.ports[1], "store", "store").await?;
    sqlx::raw_sql("BEGIN").execute(&mut client).await?;
    let undrained = limited("2s", Duration::from_millis(100)).await?;
    assert_eq!(undrained, (false, vec![(true, true)]), "whether the settings alone are left while a pooled transaction keeps the former value");
    sqlx::raw_sql("COMMIT").execute(&mut client).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SHOW statement_timeout").fetch_one(&mut client).await?, "2s", "the next transaction of the same client");
    assert_eq!(limited("2s", PATIENCE).await?, (true, Vec::new()), "a plan after the drain");
    client.close().await?;
    Ok(own.server().drop_databases(&ServerSpec { recorded: &[("store".to_owned(), roles)], .. }).await?)
}

async fn a_drain_goes_on_after_its_console_is_lost(own: &OwnServer) -> Result<(), Box<dyn Error>> {
    let pooled = own.ports[1];
    let mut client = own.login(own.ports[1], "postgres", "postgres").await?;
    sqlx::raw_sql("BEGIN").execute(&mut client).await?;
    let point = Fault::LostReply.at(2);
    let (port, _console) = wire::postgres(format!("127.0.0.1:{pooled}"), &point).await?;
    let server = own.server();
    let server = Server { hosting: Hosting::SelfHosted { pooler: Some(port.try_into()?) }, ..*server };
    let releasing = async {
        point.reached().await;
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
    let logins = [LoginSpec { role: COURIER, direct_connections: 1, pooled_clients: [("blog", 3), ("shop", 3)].into(), .. }];
    let of = |password| shop.iter().chain(blog.iter()).chain([COURIER]).map(|role| (role.to_owned(), password)).collect();
    let credentials = of(&own.password);
    let spec = ServerSpec { databases: &databases, logins: &logins, credentials: &credentials, .. };
    let plan = changes(&server, &spec).await?;
    let consumers = BTreeSet::from(["shop", "blog", COURIER]);
    let users = plan.limits.poolers(&BTreeMap::from([((), consumers)])).remove(&()).ok_or("a division without the pooler")?.users;
    let Applied { poolers, failures } = server.apply::<PostgresError>(&plan, async |_| Ok(()), |_, _| (), async |database, result| assert!(result.is_ok(), "{result:?} of {database}")).await;
    assert!(failures.is_empty(), "{failures:?} of no database");
    server.limit(&plan).await?;
    server.follow(poolers).await?;
    assert_eq!(left(&server, &spec).await?, None, "a plan of the applied limits");
    let administrator = PgPoolOptions::new().max_connections(1).connect_lazy_with(options(direct, "postgres", &own.password, "shop"));
    sqlx::raw_sql(AssertSqlSafe(format!("GRANT CONNECT ON DATABASE blog, shop TO \"{COURIER}\"; CREATE TABLE stock (); ALTER TABLE stock OWNER TO shop"))).execute(&administrator).await?;

    let mut sessions = BTreeMap::new();
    let roles = plan.roles.iter().flat_map(|(role, changes)| changes.iter().filter_map(move |change| if let RoleChange::LimitConnections(limit) = change { Some((*role, limit)) } else { None }));
    for (role, connections) in roles {
        let (total, through) = (usize::try_from(*connections)?, usize::try_from(users.get(role).map_or(0, |user| user.pool_size))?);
        let homes = if role == COURIER { ["blog", "shop"] } else { [role.trim_end_matches("_read"); 2] };
        let mut held = Vec::with_capacity(total);
        for (index, home) in homes.iter().cycle().take(total).enumerate() {
            let (port, statement) = if index < through { (pooled, "BEGIN") } else { (direct, "SELECT 1") };
            let mut client = own.login(port, role, home).await?;
            timeout(PATIENCE, sqlx::raw_sql(statement).execute(&mut client)).await.map_err(|_elapsed| format!("{role} waits for connection {index} of its {total}, {through} through PgBouncer"))??;
            held.push(client);
        }
        assert_eq!(sqlstate(own.login(direct, role, homes[0]).await)?.as_deref(), Some("53300"), "a session of {role} past its {total}");
        sessions.insert(role, held);
    }
    assert_eq!(sessions.keys().copied().collect::<Vec<_>>(), ["blog", "blog_read", COURIER, "shop", "shop_read"], "roles with a share");

    let mut held = sessions.remove("shop").ok_or("no sessions of shop")?;
    let login = sessions.get_mut("blog").and_then(|sessions| sessions.first_mut()).ok_or("no session of blog")?;
    let ServerSample { backends, exhausted_roles, oldest, .. } = ServerSample::observe(login).await?;
    let count = |role: &str| backends.iter().filter(|backend| backend.role.as_deref() == Some(role)).map(|backend| backend.count).sum::<u64>();
    assert_eq!((exhausted_roles.into_keys().collect::<Vec<_>>(), oldest), (vec!["blog".to_owned()], None), "roles at their limit and the oldest sessions, for a login without the rights of a monitor");
    assert_eq!(usize::try_from(count("shop"))?, held.len(), "sessions of another role that such a login counts");
    let [freed, .., holder, blocked] = held.as_mut_slice() else { return Err("shop has fewer than three sessions".into()) };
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
    let locked = sampled.clients().filter(|(_, status)| status.wait_event_type == Some(WaitEventType::Lock)).map(|(client, _)| (client.database.as_str(), client.role.as_deref(), client.count));
    assert_eq!(locked.collect::<Vec<_>>(), [("shop", Some("shop"), 1)], "sessions that wait for a lock");
    assert_eq!(sampled.oldest_lock_wait.map(|wait| (wait.blockers, wait.has_prepared_blocker)), Some((1, false)), "who blocks the oldest of them");
    for client in held {
        client.close().await?;
    }
    until(&administrator, "(SELECT count(*) FROM pg_stat_activity WHERE usename = 'shop') < (SELECT rolconnlimit FROM pg_roles WHERE rolname = 'shop')").await?;
    let changed = SecretString::from(unique("changed"));
    settle(&server, &ServerSpec { credentials: &of(&changed), ..spec }).await?;
    own.server().verify_login("shop", &changed, "shop").await?;
    let logged = own.docker.tail_logs(&own.project.container_name("postgres"), 10_000, Limits { .. }).await?;
    assert!(["CREATE ROLE", "ALTER ROLE"].iter().all(|statement| logged.contains(statement)), "a server that logs each definition");
    assert!([&own.password, &changed].iter().all(|password| !logged.contains(password.expose_secret())), "the log holds a password of a login that was made or changed");
    Ok(())
}

// --- [CERTIFICATES]

#[tokio::test]
async fn a_certificate_comes_changes_and_leaves_without_ending_a_session_and_keeps_distant_clients_from_plain_connections() -> Result<(), Box<dyn Error>> {
    let own = OwnServer::start(image("postgres")?, &BTreeMap::new()).await?;
    let (server, distant) = (own.server(), DistantClient::of(&own)?);
    let configured = async |tls| Box::pin(server.run(&Configuration { tls, ..own.configuration(&BTreeMap::new()) })).await;
    let reached = async |authority: Option<&str>, wanted: [bool; 2], when: &str| {
        let answering = timeout(PATIENCE, async {
            while distant.reaches(&own.password, authority) != wanted {
                sleep(Duration::from_millis(100)).await;
            }
        });
        answering.await.map_err(|_elapsed| format!("PostgreSQL and PgBouncer do not answer a distant client with {wanted:?} {when}"))
    };
    reached(None, [true; 2], "without a certificate").await?;
    let mut sessions = [own.login(own.ports[0], "postgres", "postgres").await?, own.login(own.ports[1], "postgres", "postgres").await?];

    for round in ["the first certificate", "the next one"] {
        let issued = generate_simple_self_signed(["127.0.0.1", "postgres", "postgres-pgbouncer"].map(str::to_owned))?;
        let chain = issued.cert.pem();
        let tls = |plaintext| Some(ServerTls { chain: chain.clone(), key: issued.signing_key.serialize_pem().into(), plaintext });
        configured(tls(BTreeSet::new())).await?;
        reached(Some(&chain), [true; 2], &format!("that trusts {round}")).await?;
        reached(None, [false; 2], &format!("without encryption under {round}")).await?;
        for port in own.ports {
            own.login(port, "postgres", "postgres").await?.close().await?;
            let trusting = zirbana_postgres::Connection { port, tls: &Tls::Authority(chain.clone()), password: &own.password, .. };
            trusting.with_session(async |session| Ok(session.ping().await?)).await?;
        }
        configured(tls(["198.51.100.0/24".parse()?].into())).await?;
        reached(None, [true; 2], "from a network whose clients may do without").await?;
    }
    configured(None).await?;
    reached(None, [true; 2], "after the certificate left").await?;
    for session in &mut sessions {
        session.ping().await.map_err(|ended| format!("a change of certificates ended an open session: {ended}"))?;
    }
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
    assert_eq!(declared.left(applied).await?, None, "a plan of what was applied");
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

    server.administer(format!("ALTER DATABASE {} SET work_mem = '7MB'", declared.name)).await?;
    let keeping = DatabaseSpec { undeclared_settings: UndeclaredSettings::Keep, ..declared.spec() };
    let kept = async || sqlx::query_scalar::<_, String>("SELECT current_setting('work_mem')").fetch_one(&mut login(server.port, &declared.name, &password, &declared.name).await?).await;
    declared.reconcile(keeping).await?;
    assert_eq!((declared.left(keeping).await?, kept().await?.as_str()), (None, "7MB"), "a setting nobody declared, where those stay");
    declared.reconcile(declared.spec()).await?;
    assert_ne!(kept().await?, "7MB", "the same setting, where those are reset");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_reload_killed_at_any_step_reaches_pooled_sessions_with_the_next_run() -> Result<(), Box<dyn Error>> {
    let first = stated(&[("log_disconnections", "off"), ("shop.region", "eu")]);
    let own = OwnServer::start(image("postgres")?, &first).await?;
    let (Host::Socket(api) | Host::VirtualMachine(api)) = own.docker.host() else { return Err("Docker has no local socket".into()) };
    let ([direct, pooled], server) = (own.ports, own.server());
    let swept = sweep(Fault::CrashAfter, 1, async |point| {
        let folder = TempDir::new_in("/tmp")?;
        let socket = folder.path().join("docker.sock");
        let _api = wire::http(&socket, api, point, |method, _| !method.is_safe())?;
        let (server_port, _server) = wire::postgres(format!("127.0.0.1:{direct}"), point).await?;
        let (pooler_port, _pooler) = wire::postgres(format!("127.0.0.1:{pooled}"), point).await?;
        let docker = Docker::connect(Host::socket(&socket))?;
        let container = Container { docker: &docker, project: &own.project, name: "postgres", .. };
        let administrator = zirbana_postgres::Connection { port: server_port.try_into()?, ..server.administrator };
        let hosting = Hosting::SelfHosted { pooler: Some(pooler_port.try_into()?) };
        server.reload(&own.configuration(&first)).await?;
        serves(&own, &first, "before the cut").await?;
        let wanted = stated(&[("log_disconnections", "on"), ("shop.region", "us")]);
        point.run(Box::pin(container.server(Server { administrator, hosting, ..*server }).reload(&own.configuration(&wanted)))).await.transpose()?;
        server.reload(&own.configuration(&wanted)).await?;
        serves(&own, &wanted, &format!("after the next run, {point}")).await
    });
    Ok(swept.await.map(drop).map_err(|broken| broken.to_string())?)
}
