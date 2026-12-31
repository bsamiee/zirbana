use core::error::Error;
use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;

use futures::future::join3;
use rcgen::generate_simple_self_signed;
use secrecy::{ExposeSecret, SecretString};
use sqlx::{Connection, PgConnection};
use tokio::time::timeout;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker_tests::{docker, unique_name};
use zirbana_faults::{Fault, sweep, wire};
use zirbana_postgres::connection::Tls;
use zirbana_postgres::databases::{Applied, DatabaseChange, UndeclaredSettings};
use zirbana_postgres::docker::{Configuration, Instance, ServerTls, sample};
use zirbana_postgres::installation::{POOLER_PORT, PORT, RoleNames};
use zirbana_postgres::roles::{LoginSpec, PoolerChanges};
use zirbana_postgres::statistics::{Sample, ServerSample, WaitEventType};
use zirbana_postgres::{DatabaseSpec, Demand, Hosting, PostgresError, Server, ServerSpec};
use zirbana_postgres_tests::{OwnServer, eventually, image, sqlstate, unique};

use super::{App, interrupted, left, planned};
use crate::fixtures::{database_spec, stated};

// --- [VALUES] --------------------------------------------------------------------------

const PATIENCE: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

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
        docker(&["run", "--detach", "--init", "--name", &container, "--network", &own.docker.project.network().name, "--cap-add=NET_ADMIN", "--entrypoint=sh", &image, "-ec", ADDRESSED], "")?;
        let servers = [("postgres", PORT), ("postgres-pgbouncer", POOLER_PORT)].try_map(|(name, port)| {
            let unit = own.docker.project.container_name(name);
            docker(&["run", "--rm", "--network", &format!("container:{unit}"), "--cap-add=NET_ADMIN", "--entrypoint=ip", &image, "route", "add", "198.51.100.7/32", "dev", "eth0"], "")?;
            let address = docker(&["container", "inspect", "--format", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", &unit], "")?;
            Ok::<_, io::Error>(format!("host={name} hostaddr={address} port={port} user=postgres sslrootcert=/tmp/authority.pem"))
        });
        Ok(Self { container, servers: servers? })
    }

    async fn reaches(&self, password: &SecretString, authority: Option<&str>, expected: [bool; 2]) -> Result<(), Box<dyn Error>> {
        const SIGN_IN: &str = r#"cat >/tmp/authority.pem; exec psql -X -c "SELECT 1" "$1""#;
        let (password, mode) = (format!("PGPASSWORD={}", password.expose_secret()), authority.map_or("disable", |_| "verify-full"));
        let signs_in =
            |server| docker(&["exec", "--interactive", "--env", &password, &self.container, "sh", "-ec", SIGN_IN, "sh", &format!("{server} sslmode={mode}")], authority.unwrap_or_default()).is_ok();
        eventually(async || {
            let answered = self.servers.each_ref().map(signs_in);
            Ok((answered == expected).ok_or_else(|| format!("whether PostgreSQL and PgBouncer answer with sslmode={mode}: {answered:?}")))
        })
        .await
    }
}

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

fn with(settings: &BTreeMap<String, String>, changed: &[(&str, &str)]) -> BTreeMap<String, String> { settings.clone().into_iter().chain(stated(changed)).collect() }

fn mentions<T>(refused: &Result<T, PostgresError>, words: &[&str]) -> bool {
    refused.as_ref().is_err_and(|failure| {
        let message = Report::new(failure).to_string();
        words.iter().any(|word| message.contains(word))
    })
}

async fn lines(connection: &mut PgConnection, statement: &'static str) -> Result<BTreeSet<String>, sqlx::Error> { Ok(sqlx::query_scalar(statement).fetch_all(connection).await?.into_iter().collect()) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SERVER]

#[tokio::test]
async fn a_server_keeps_its_former_settings_until_new_ones_hold() -> Result<(), Box<dyn Error>> {
    const BACKEND: &str = "SELECT pg_backend_pid()";
    const REFUSED: [(&str, &str); 8] = [
        ("work_mem", "6MB"),
        ("block_size", "4096"),
        ("nonexistent_setting", "on"),
        ("log_min_duration_statement", "often"),
        ("max_connections", "many"),
        ("shared_preload_libraries", "nope"),
        ("wal_level", "minimal"),
        ("archive_mode", "on"),
    ];
    let first = stated(&[("log_disconnections", "off"), ("log_line_prefix", "it's \\ 5\n"), ("log_min_duration_statement", "500ms"), ("max_connections", "40"), ("shop.region", "eu")]);
    let own = OwnServer::start(image("postgres")?, &first).await?;
    let (server, [direct, pooled]) = (own.server(), own.ports);
    let run = async |settings: &BTreeMap<String, String>| Box::pin(server.run(&own.configured(settings))).await;
    serves(&own, &with(&first, &[("shared_buffers", "256MB")]), "of the first start, with a quarter of the memory").await?;

    let (second, mut open) = (stated(&[("log_disconnections", "on"), ("log_statement", "ddl"), ("max_connections", "40"), ("shop.region", "us")]), own.login(direct, "postgres", "postgres").await?);
    let former = own.configured(&second);
    Box::pin(server.run(&Configuration { memory: former.memory.and_then(|bytes| bytes.checked_add(1 << 26)), ..former })).await?;
    serves(&own, &with(&second, &[("log_min_duration_statement", "-1"), ("shared_buffers", "256MB")]), "after a reload, where a withdrawn setting returns to its default").await?;
    let mut client = own.login(pooled, "postgres", "postgres").await?;
    let served = sqlx::query_scalar::<_, i32>(BACKEND).fetch_one(&mut client).await?;
    for logged in ["mod", "ddl"] {
        run(&with(&second, &[("log_statement", logged)])).await?;
    }
    assert_eq!(sqlx::query_scalar::<_, i32>(BACKEND).fetch_one(&mut client).await?, served, "PgBouncer dropped a session that takes the new setting by itself");

    own.execute("postgres", &["ALTER SYSTEM SET work_mem = '5MB'"]).await?;
    let foreign = Box::pin(server.container().server(Server { system: Some(1), ..*server }).run(&own.configured(&second))).await;
    assert!(matches!(foreign, Err(PostgresError::ClusterMismatch { expected: 1, .. })), "{foreign:?} from another cluster than the recorded one");
    for (name, value) in REFUSED {
        let refused = run(&with(&second, &[(name, value)])).await;
        assert!(mentions(&refused, &[name, value]), "{refused:?} for {name} = {value}");
        serves(&own, &second, &format!("after {name} = {value}")).await?;
        let left = server.setting_changes(&own.configured(&second)).await?;
        assert!(left.loaded && [&left.reload, &left.restart, &left.reconnect].into_iter().all(BTreeSet::is_empty), "{left:?} in the file after {name} = {value}");
    }
    open.ping().await.map_err(|ended| format!("a reload or a refused setting ended an open session: {ended}"))?;

    let third = with(&second, &[("max_connections", "60")]);
    run(&third).await?;
    serves(&own, &third, "after a restart").await?;
    let restated = with(&third, &[("max_worker_processes", "8")]);
    let mut open = own.login(direct, "postgres", "postgres").await?;
    run(&restated).await?;
    open.ping().await.map_err(|ended| format!("a limit stated at the value it has ended an open session: {ended}"))?;
    let restarts = [server.setting_changes(&own.configured(&restated)).await?.restart, server.setting_changes(&own.configured(&third)).await?.restart];
    assert_eq!(restarts, [BTreeSet::new(), BTreeSet::from(["max_worker_processes".to_owned()])], "a limit in the file, and one that leaves it");

    own.docker.api().stop_container(&own.container(), None).await?;
    let fourth = with(&third, &[("max_locks_per_transaction", "128")]);
    run(&fourth).await?;
    serves(&own, &fourth, "of a server that was stopped").await
}

#[tokio::test]
async fn pooled_clients_take_a_new_value_between_transactions_also_when_the_console_is_lost() -> Result<(), Box<dyn Error>> {
    let (own, roles) = (OwnServer::start(image("postgres")?, &BTreeMap::new()).await?, RoleNames::derived("store"));
    let (server, credentials) = (own.server(), roles.iter().map(|role| (role, &own.password)).collect::<BTreeMap<_, _>>());
    let limited = async |limit: &str, drain| {
        let (settings, server) = (stated(&[("statement_timeout", limit), ("temp_file_limit", "1GB")]), Server { drain, ..*server });
        let spec = ServerSpec { databases: vec![DatabaseSpec { settings: &settings, ..database_spec(&roles) }], credentials: credentials.clone(), .. };
        server.reconcile(&spec).await?;
        let plan = planned(&server, &spec).await?;
        let is_settled = plan.is_empty();
        Ok::<_, PostgresError>((is_settled, plan.databases.into_values().map(|database| matches!(database.changes[..], [DatabaseChange::Configure(_)])).collect::<Vec<_>>()))
    };
    assert_eq!(limited("1s", PATIENCE).await?, (true, Vec::new()), "a plan of the applied database");
    let mut client = own.login(own.ports[1], "store", "store").await?;
    sqlx::raw_sql("BEGIN").execute(&mut client).await?;
    assert_eq!(limited("2s", Duration::from_millis(100)).await?, (false, vec![true]), "whether the settings alone are left while a pooled transaction keeps the former value");
    sqlx::raw_sql("COMMIT").execute(&mut client).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SHOW statement_timeout").fetch_one(&mut client).await?, "2s", "the next transaction of the same client");
    assert_eq!(limited("2s", PATIENCE).await?, (true, Vec::new()), "a plan after the drain");

    sqlx::raw_sql("BEGIN").execute(&mut client).await?;
    let point = Fault::LostReply.at(7);
    let (port, _console) = wire::postgres(format!("127.0.0.1:{}", own.ports[1]), &point).await?;
    let server = Server { hosting: Hosting::SelfHosted { pooler: Some(port.try_into()?) }, ..*server };
    let (pooler, renewed) = (server.pooler().ok_or("no pooler beside the server")?, PoolerChanges { databases: BTreeSet::from(["store".to_owned()]), ..PoolerChanges::default() });
    let releasing = async {
        point.reached().await;
        sqlx::raw_sql("COMMIT").execute(&mut client).await
    };
    let (delayed, released) = tokio::join!(pooler.follow(&renewed, PATIENCE), releasing);
    released?;
    assert_eq!(delayed?, BTreeSet::new(), "PgBouncer closed its former sessions, and the wait for that ended with a lost answer");
    Ok(())
}

#[tokio::test]
async fn each_role_gets_its_share_and_samples_name_who_waits() -> Result<(), Box<dyn Error>> {
    const COURIER: &str = "côté $1";
    const BLOCKED: &str = "EXISTS (SELECT FROM pg_locks WHERE clock_timestamp() - waitstart > current_setting('deadlock_timeout')::interval)";
    let own = OwnServer::start(image("postgres")?, &stated(&[("log_statement", "ddl"), ("max_connections", "60")])).await?;
    let ([direct, pooled], server, changed) = (own.ports, own.server(), SecretString::from(unique("changed")));
    let (shop, blog, bounded) = (RoleNames::derived("shop"), RoleNames::derived("blog"), stated(&[("temp_file_limit", "1GB")]));
    let databases = [(&shop, 2), (&blog, 0)].map(|(roles, replicas)| DatabaseSpec { settings: &bounded, demand: Demand { replicas, .. }, ..database_spec(roles) }).into();
    let logins = vec![LoginSpec { role: COURIER, direct_connections: 1, pooled_clients: [("blog", 3), ("shop", 3)].into(), .. }];
    let [credentials, next] = [&own.password, &changed].map(|password| shop.iter().chain(blog.iter()).chain([COURIER]).map(|role| (role, password)).collect());
    let spec = ServerSpec { databases, logins, credentials, .. };
    let plan = planned(&server, &spec).await?;
    let users = plan.limits.pooler(|_| true).users;
    let Applied { poolers, failures } = server.apply(&plan).await;
    assert!(failures.is_empty(), "{failures:?}");
    server.follow(poolers).await?;
    assert_eq!(left(&server, &spec).await?, None, "a plan of the applied limits");
    own.execute("shop", &[&format!("GRANT CONNECT ON DATABASE blog, shop TO \"{COURIER}\"; CREATE TABLE stock (); ALTER TABLE stock OWNER TO shop")]).await?;

    let mut sessions = BTreeMap::<&str, Vec<PgConnection>>::new();
    for (&role, &connections) in &plan.limits.roles {
        let (total, through) = (usize::try_from(connections)?, usize::try_from(users.get(role).map_or(0, |user| user.pool_size))?);
        let homes = match role {
            COURIER => ["blog", "shop"],
            app => [app.trim_end_matches("_read"); 2],
        };
        let ways = iter::chain(iter::repeat_n((pooled, "BEGIN"), through), iter::repeat((direct, "SELECT 1")));
        let held = sessions.entry(role).or_default();
        for (index, ((port, statement), home)) in ways.zip(homes.iter().cycle()).take(total).enumerate() {
            let mut client = own.login(port, role, home).await?;
            timeout(PATIENCE, sqlx::raw_sql(statement).execute(&mut client)).await.map_err(|_elapsed| format!("{role} waits for connection {index} of its {total}, {through} through PgBouncer"))??;
            held.push(client);
        }
        assert_eq!(sqlstate(own.login(direct, role, homes[0]).await)?.as_deref(), Some("53300"), "a session of {role} past its {total}");
    }
    assert_eq!(sessions.keys().copied().collect::<Vec<_>>(), ["blog", "blog_read", COURIER, "shop", "shop_read"], "roles with a share");

    let mut held = sessions.remove("shop").ok_or("no sessions of shop")?;
    let login = sessions.get_mut("blog").and_then(|sessions| sessions.first_mut()).ok_or("no session of blog")?;
    let ServerSample { backends, exhausted_roles, oldest, .. } = ServerSample::observe(login).await?;
    let counted = backends.iter().filter(|backend| backend.role.as_deref() == Some("shop")).map(|backend| backend.count).sum::<u64>();
    assert_eq!((exhausted_roles.into_keys().collect::<Vec<_>>(), oldest, usize::try_from(counted)?), (vec!["blog".to_owned()], None, held.len()), "what a login without the rights of a monitor sees");
    let [freed, .., holder, blocked] = held.as_mut_slice() else { return Err("shop has fewer than three sessions".into()) };
    sqlx::raw_sql("BEGIN; LOCK TABLE stock").execute(&mut *holder).await?;
    let mut late = own.login(pooled, "shop", "shop").await?;
    let watching = async {
        own.until("shop", BLOCKED).await?;
        let queued = eventually(async || {
            let pools = server.pooler().ok_or("no pooler beside the server")?.sample().await?.pools;
            let waiting = pools.into_iter().filter(|pool| pool.waiting_clients > 0).map(|pool| (pool.database, pool.user, pool.waiting_clients)).collect::<Vec<_>>();
            Ok((!waiting.is_empty()).ok_or("nobody waits for PgBouncer").map(|()| waiting))
        });
        let (queued, sampled) = (queued.await?, sample::<ServerSample>(&own.docker, &own.container()).await?);
        for session in [holder, freed] {
            sqlx::raw_sql("ROLLBACK").execute(session).await?;
        }
        Ok::<_, Box<dyn Error>>((queued, sampled))
    };
    let (read, asked, watched) = timeout(PATIENCE, join3(sqlx::raw_sql("TABLE stock").execute(blocked), sqlx::raw_sql("SELECT 1").execute(&mut late), watching)).await?;
    let (queued, sampled) = watched?;
    read.and(asked)?;
    assert_eq!(queued, [("shop".to_owned(), "shop".to_owned(), 1)], "clients that wait for PgBouncer");
    let locked = sampled.clients().filter(|(_, status)| status.wait_event_type == Some(WaitEventType::Lock)).map(|(client, _)| (client.database.as_str(), client.role.as_deref(), client.count));
    assert_eq!(locked.collect::<Vec<_>>(), [("shop", Some("shop"), 1)], "sessions that wait for a lock");
    assert_eq!(sampled.oldest_lock_wait.map(|wait| (wait.blockers, wait.has_prepared_blocker)), Some((1, false)), "who blocks the oldest of them");

    for client in held {
        client.close().await?;
    }
    own.until("postgres", "(SELECT count(*) FROM pg_stat_activity WHERE usename = 'shop') < (SELECT rolconnlimit FROM pg_roles WHERE rolname = 'shop')").await?;
    server.reconcile(&ServerSpec { credentials: next, ..spec }).await?;
    server.verify_login("shop", &changed, "shop").await?;
    let logged = own.docker.tail_logs(&own.container(), 10_000, Limits { .. }).await?;
    assert_eq!(
        ["CREATE ROLE", "ALTER ROLE", own.password.expose_secret(), changed.expose_secret()].map(|text| logged.contains(text)),
        [true, true, false, false],
        "a server that logs each definition, and passwords that were set"
    );
    Ok(())
}

#[tokio::test]
async fn a_reload_killed_at_any_step_reaches_pooled_sessions_with_the_next_run() -> Result<(), Box<dyn Error>> {
    let [first, wanted] = [[("log_disconnections", "off"), ("shop.region", "eu")], [("log_disconnections", "on"), ("shop.region", "us")]].map(|settings| stated(&settings));
    let own = OwnServer::start(image("postgres")?, &first).await?;
    let server = own.server();
    let swept = sweep(Fault::CrashAfter, 1, async |point| {
        server.reload(&own.configured(&first)).await?;
        serves(&own, &first, "before the cut").await?;
        interrupted(&server, point, async |cut: Instance<'_>| cut.reload(&own.configured(&wanted)).await).await?.transpose()?;
        server.reload(&own.configured(&wanted)).await?;
        serves(&own, &wanted, &format!("after the next run, {point}")).await
    });
    Ok(swept.await.map(drop).map_err(|broken| broken.to_string())?)
}

// --- [CERTIFICATES]

#[tokio::test]
async fn a_certificate_comes_changes_and_leaves_without_ending_a_session_and_keeps_distant_clients_from_plain_connections() -> Result<(), Box<dyn Error>> {
    let own = OwnServer::start(image("postgres")?, &BTreeMap::new()).await?;
    let (server, distant, password) = (own.server(), DistantClient::of(&own)?, &own.password);
    let configured = async |tls| Box::pin(server.run(&Configuration { tls, ..own.configuration.clone() })).await;
    distant.reaches(password, None, [true; 2]).await?;
    let mut sessions = [own.login(own.ports[0], "postgres", "postgres").await?, own.login(own.ports[1], "postgres", "postgres").await?];
    for _ in ["the first certificate", "the next one"] {
        let issued = generate_simple_self_signed(["127.0.0.1", "postgres", "postgres-pgbouncer"].map(str::to_owned))?;
        let chain = issued.cert.pem();
        let tls = |plaintext| Some(ServerTls { chain: chain.clone(), key: issued.signing_key.serialize_pem().into(), plaintext });
        configured(tls(BTreeSet::new())).await?;
        distant.reaches(password, Some(&chain), [true; 2]).await?;
        distant.reaches(password, None, [false; 2]).await?;
        for port in own.ports {
            own.login(port, "postgres", "postgres").await?.close().await?;
            let trusting = zirbana_postgres::Connection { port, tls: &Tls::Authority(chain.clone()), password, .. };
            trusting.with_session(async |session| Ok(session.ping().await?)).await?;
        }
        configured(tls(["198.51.100.0/24".parse()?].into())).await?;
        distant.reaches(password, None, [true; 2]).await?;
    }
    configured(None).await?;
    distant.reaches(password, None, [true; 2]).await?;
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
    let app = App::new("tests")?;
    let versions = |named: &[(&str, Option<&str>)]| named.iter().map(|&(name, version)| (name.to_owned(), version.map(str::to_owned))).collect::<BTreeMap<_, _>>();
    let pinned = versions(&[("citext", Some("1.6")), ("earthdistance", None), ("vector", None)]);
    let settings = stated(&[("Statement_Timeout", "0.5min"), ("search_path", "public, \"Tiles\""), ("hnsw.ef_search", "80"), ("temp_file_limit", "15MB")]);
    let applied = DatabaseSpec { extensions: &pinned, settings: &settings, ..app.spec() };
    app.reconcile(applied).await?;
    assert_eq!(app.left(applied).await?, None, "a plan of what was applied");
    let mut session = app.login(&app.roles.writer).await?;
    let read = "SELECT concat_ws(' | ', current_setting('statement_timeout'), current_setting('search_path'), current_setting('hnsw.ef_search'), current_setting('temp_file_limit'),
                       (SELECT extversion FROM pg_extension WHERE extname = 'citext'), cube_dim(ll_to_earth(35, 51)))";
    let seen = sqlx::query_scalar::<_, String>(read).fetch_one(&mut session).await?;
    assert_eq!(seen, "30s | public, \"Tiles\" | 80 | 15MB | 1.6 | 3", "what the app reads, with an extension that needs another");

    let before = lines(&mut session, HELD).await?;
    for (name, version, value) in [("absent", None, None), ("citext", Some("0.1"), None), ("transaction_isolation", None, Some("serializable")), ("hnsw.ef_search", None, Some("many"))] {
        let extensions = if value.is_none() { versions(&[(name, version)]) } else { pinned.clone() };
        let changed = value.map_or_else(|| settings.clone(), |value| with(&settings, &[(name, value)]));
        let refused = app.reconcile(DatabaseSpec { extensions: &extensions, settings: &changed, ..applied }).await;
        assert!(matches!(&refused, Err(failure) if Report::new(failure).to_string().contains(name)), "{refused:?} for {name}");
        assert_eq!(lines(&mut session, HELD).await?, before, "after refusing {name}");
    }

    app.reconcile(DatabaseSpec { extensions: &versions(&[("citext", None)]), ..app.spec() }).await?;
    let current = "SELECT name || ' ' || default_version FROM pg_available_extensions WHERE name IN ('citext', 'cube', 'earthdistance', 'plpgsql', 'vector')";
    let newest = lines(&mut session, current).await?;
    assert_eq!(lines(&mut session, HELD).await?, newest, "an unpinned extension moves to its default version and no undeclared one is dropped");

    app.server.administer(format!("ALTER DATABASE {} SET work_mem = '7MB'", app.name)).await?;
    let keeping = DatabaseSpec { undeclared_settings: UndeclaredSettings::Keep, ..app.spec() };
    let kept = async || sqlx::query_scalar::<_, String>("SELECT current_setting('work_mem')").fetch_one(&mut app.login(&app.roles.writer).await?).await;
    app.reconcile(keeping).await?;
    assert_eq!((app.left(keeping).await?, kept().await?.as_str()), (None, "7MB"), "a setting nobody declared, where those stay");
    app.reconcile(app.spec()).await?;
    assert_ne!(kept().await?, "7MB", "the same setting, where those are reset");
    Ok(())
}
