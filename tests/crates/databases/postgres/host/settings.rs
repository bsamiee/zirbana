use core::assert_matches;
use core::error::Error;
use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;

use futures::future::join;
use rcgen::generate_simple_self_signed;
use secrecy::{ExposeSecret, SecretString};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tokio::time::timeout;
use zirbana_docker_tests::{docker, unique_name};
use zirbana_postgres::connection::Access;
use zirbana_postgres::databases::{Acquisition, Contents, UndeclaredSettings};
use zirbana_postgres::docker::{Configuration, ServerTls};
use zirbana_postgres::installation::{ADMINISTRATOR, Installation, POOLER_PORT, PORT, RoleNames};
use zirbana_postgres::pgbouncer::{PoolerLimits, UserLimits};
use zirbana_postgres::roles::LoginSpec;
use zirbana_postgres::schema::execution::{Limits, Session};
use zirbana_postgres::statistics::{DatabaseSample, Problem, Sample, ServerSample};
use zirbana_postgres::{DatabaseSpec, Demand, PostgresError, ServerSpec};
use zirbana_postgres_tests::{OwnServer, SharedServer, eventually, sqlstate, stated, unique};

use super::{App, left, planned};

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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn serves(own: &OwnServer, declared: &BTreeMap<String, String>, when: &str) -> Result<(), Box<dyn Error>> {
    let read = "SELECT name, current_setting(name) FROM unnest($1::text[]) given(name)";
    let mut session = own.login(own.port, ADMINISTRATOR, ADMINISTRATOR).await?;
    let held = sqlx::query_as::<_, (String, String)>(read).bind(declared.keys().cloned().collect::<Vec<_>>()).fetch_all(&mut session).await?;
    assert_eq!(held.into_iter().collect::<BTreeMap<_, _>>(), *declared, "a session {when}");
    Ok(())
}

fn names<T>(refused: &Result<T, PostgresError>, words: &[&str]) -> bool { refused.as_ref().is_err_and(|failure| words.iter().any(|word| Report::new(failure).to_string().contains(word))) }

// --- [FIXTURES] ------------------------------------------------------------------------

fn with(settings: &BTreeMap<String, String>, changed: &[(&str, &str)]) -> BTreeMap<String, String> { settings.clone().into_iter().chain(stated(changed)).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SERVER]

#[tokio::test]
async fn a_server_keeps_its_former_settings_until_new_ones_hold() -> Result<(), Box<dyn Error>> {
    const DERIVED: (&str, &str) = ("shared_buffers", "256MB");
    const REFUSED: [(&str, &str); 7] = [
        ("work_mem", "6MB"),
        ("block_size", "4096"),
        ("nonexistent_setting", "on"),
        ("log_min_duration_statement", "often"),
        ("max_connections", "many"),
        ("shared_preload_libraries", "nope"),
        ("wal_level", "minimal"),
    ];
    let first = stated(&[("log_disconnections", "off"), ("log_line_prefix", "it's \\ 5\n"), ("log_min_duration_statement", "500ms"), ("max_connections", "40"), ("shop.region", "eu")]);
    let own = OwnServer::with("postgres", first.clone()).await?;
    serves(&own, &with(&first, &[DERIVED, ("wal_compression", "zstd")]), "of the first start, with a quarter of the memory and compressed WAL").await?;
    let server = own.server();
    let run = async |settings: &BTreeMap<String, String>| {
        let former = own.configured(settings);
        Box::pin(server.run(&Configuration { memory: former.memory.and_then(|bytes| bytes.checked_add(1 << 26)), ..former })).await
    };

    let reloaded = stated(&[("log_disconnections", "on"), ("log_statement", "ddl"), ("max_connections", "40"), ("shop.region", "us")]);
    let restarted = with(&reloaded, &[("max_connections", "60")]);
    let restated = with(&restarted, &[("max_worker_processes", "8")]);
    for (settings, supplied, restarts) in [(&reloaded, ("log_min_duration_statement", "-1"), false), (&restarted, DERIVED, true), (&restated, DERIVED, false)] {
        let mut open = own.login(own.port, ADMINISTRATOR, ADMINISTRATOR).await?;
        run(settings).await?;
        serves(&own, &with(settings, &[supplied]), &format!("with {settings:?}")).await?;
        assert_eq!(open.ping().await.is_err(), restarts, "whether {settings:?} ended an open session");
    }

    own.execute(ADMINISTRATOR, &["ALTER SYSTEM SET work_mem = '5MB'"]).await?;
    let mut open = own.login(own.port, ADMINISTRATOR, ADMINISTRATOR).await?;
    for (name, value) in REFUSED {
        let refused = run(&with(&restated, &[(name, value)])).await;
        assert!(names(&refused, &[name, value]), "{refused:?} for {name} = {value}");
        serves(&own, &restated, &format!("after {name} = {value}")).await?;
        let left = server.setting_changes(&own.configured(&restated)).await?;
        assert!(left.loaded && [&left.reload, &left.restart, &left.reconnect].into_iter().all(BTreeSet::is_empty), "{left:?} in the file after {name} = {value}");
    }
    open.ping().await.map_err(|ended| format!("a refused setting ended an open session: {ended}"))?;
    own.docker.api().stop_container(&own.container(), None).await?;
    let last = with(&restated, &[("max_locks_per_transaction", "128")]);
    run(&last).await?;
    serves(&own, &last, "of a server that was stopped").await
}

// --- [SHARES]

#[tokio::test]
async fn each_role_gets_its_share_and_a_login_learns_who_waits_or_is_at_its_limit() -> Result<(), Box<dyn Error>> {
    const PATIENCE: Duration = Duration::from_secs(30);
    const COURIER: &str = "côté $1";
    const BLOCKED: &str = "EXISTS (SELECT FROM pg_locks WHERE clock_timestamp() - waitstart > current_setting('deadlock_timeout')::interval)";
    let own = OwnServer::with("postgres", stated(&[("log_statement", "ddl"), ("max_connections", "60")])).await?;
    let (server, pooler, changed) = (own.server(), own.beside("beside")?, SecretString::from(unique("changed")));
    let ([shop, blog], bounded) = (["shop", "blog"].map(RoleNames::derived), stated(&[("temp_file_limit", "1GB")]));
    let acquisition = Acquisition::Create(Contents { settings: &bounded, .. });
    let databases = [(&shop, 2), (&blog, 0)].map(|(roles, replicas)| DatabaseSpec { name: &roles.writer, roles, acquisition, demand: Demand { replicas, .. }, .. }).into();
    let logins = vec![LoginSpec { role: COURIER, databases: ["blog", "shop"].into(), .. }];
    let [credentials, next] = [&own.password, &changed].map(|password| shop.iter().chain(blog.iter()).chain([COURIER]).map(|role| (role, password)).collect());
    let spec = ServerSpec { databases, logins, credentials, .. };
    let plan = planned(&server, &spec).await?;
    let limits = plan.limits.pooler(|_| true);
    let failures = server.apply(&plan).await;
    assert!(failures.is_empty(), "{failures:?}");
    own.pool(&pooler, &["shop", "blog"], limits.clone(), None).await?;
    assert_eq!(left(&server, &spec).await?, None, "a plan of the applied limits");
    own.execute("shop", &[&format!("GRANT CONNECT ON DATABASE blog, shop TO \"{COURIER}\"; CREATE TABLE stock (); ALTER TABLE stock OWNER TO shop")]).await?;

    let through = Access::Transaction.name("shop");
    let (mut owner, mut companion) = (own.login(pooler.port, "shop", &through).await?, own.login(pooler.port, "shop", &through).await?);
    let pooled = Session::open(&mut owner, &mut companion, Limits { .. }, &|_| ()).await.map(drop);
    assert_matches!(pooled, Err(PostgresError::Refused { reason, .. }) if reason.contains("pooler"), "a schema change whose two connections share one session of the server");
    drop((owner, companion));

    let mut sessions = BTreeMap::<&str, Vec<PgConnection>>::new();
    for (role, homes) in [("shop", ["shop"; 2]), ("shop_read", ["shop"; 2]), ("blog", ["blog"; 2]), ("blog_read", ["blog"; 2]), (COURIER, ["blog", "shop"])] {
        let (total, through) = (usize::try_from(plan.limits.roles[role])?, usize::try_from(limits.users.get(role).map_or(0, |user| user.pool_size))?);
        let ways = iter::chain(iter::repeat_n((pooler.port, Access::Transaction, "BEGIN"), through), iter::repeat((own.port, Access::Session, "SELECT 1")));
        let held = sessions.entry(role).or_default();
        for (index, ((port, access, statement), home)) in ways.zip(homes.iter().cycle()).take(total).enumerate() {
            let mut client = own.login(port, role, &access.name(home)).await?;
            timeout(PATIENCE, sqlx::raw_sql(statement).execute(&mut client)).await.map_err(|_elapsed| format!("{role} waits for connection {index} of its {total}, {through} through PgBouncer"))??;
            held.push(client);
        }
        assert_eq!(sqlstate(own.login(own.port, role, homes[0]).await)?.as_deref(), Some("53300"), "a session of {role} past its {total}");
    }

    let mut held = sessions.remove("shop").ok_or("no sessions of shop")?;
    let [.., holder, blocked] = held.as_mut_slice() else { return Err("shop has a single session".into()) };
    let observer = sessions.get_mut("blog").and_then(|sessions| sessions.last_mut()).ok_or("no session of blog")?;
    sqlx::raw_sql("BEGIN; LOCK TABLE stock").execute(&mut *holder).await?;
    let watching = async {
        own.until("shop", BLOCKED).await?;
        let ServerSample { problems, .. } = ServerSample::observe(observer).await?;
        sqlx::raw_sql("ROLLBACK").execute(holder).await?;
        let exhausted = problems.iter().filter_map(|problem| if let Problem::RoleConnectionLimit { role, .. } = problem { Some(role.clone()) } else { None }).collect::<Vec<_>>();
        let waiting = problems.iter().find_map(|problem| if let Problem::LockWait { blockers, blocker, .. } = problem { Some((*blockers, blocker.is_some())) } else { None });
        Ok::<_, Box<dyn Error>>((exhausted, waiting))
    };
    let (read, sampled) = timeout(PATIENCE, join(sqlx::raw_sql("TABLE stock").execute(blocked), watching)).await?;
    read?;
    assert_eq!(
        sampled?,
        (vec!["blog".to_owned()], Some((1, true))),
        "what a login without the rights of a monitor learns: that its role is at its limit, and how many block the session that waits longest, one of them by its process"
    );

    drop((held, sessions));
    own.until(ADMINISTRATOR, "(SELECT count(*) FROM pg_stat_activity WHERE usename = 'shop') < (SELECT rolconnlimit FROM pg_roles WHERE rolname = 'shop')").await?;
    server.reconcile(&ServerSpec { credentials: next, ..spec }).await?;
    server.verify_login("shop", &changed, "shop").await?;
    let logged = own.docker.tail_logs(&own.container(), 10_000, PATIENCE).await?;
    let words = ["CREATE ROLE", "ALTER ROLE", own.password.expose_secret(), changed.expose_secret()];
    assert_eq!(words.map(|word| logged.contains(word)), [true, true, false, false], "a server that logs each definition, and passwords that were set");
    Ok(())
}

// --- [SAMPLES]

#[tokio::test]
async fn a_database_and_its_server_count_the_same_things_under_the_same_names() -> Result<(), Box<dyn Error>> {
    let database = SharedServer::of_this_run()?.database("sampled").await?;
    let mut connection = database.pool.acquire().await?;
    let (own, server) = (DatabaseSample::observe(&mut connection).await?, ServerSample::observe(&mut connection).await?);
    let [own, server] = [own.readings, server.readings].map(|readings| {
        let of_database = readings.into_iter().filter(|reading| reading.attributes.get("db.namespace").is_some_and(|name| *name == database.name));
        of_database.map(|reading| reading.name).collect::<BTreeSet<_>>()
    });
    let alone = [&own - &server, &server - &own].map(|names| names.into_iter().collect::<Vec<_>>().join(" "));
    assert_eq!(alone, ["postgresql.db_size", "postgresql.backend.waits postgresql.backends"], "what one of both samples reads alone");
    Ok(())
}

// --- [CERTIFICATES]

#[tokio::test]
async fn a_certificate_comes_changes_and_leaves_without_ending_a_session_and_keeps_distant_clients_from_plain_connections() -> Result<(), Box<dyn Error>> {
    let own = OwnServer::start().await?;
    let (server, pooler, password) = (own.server(), own.beside("postgres")?, &own.password);
    let configured = async |tls: Option<ServerTls>| {
        Box::pin(server.run(&Configuration { tls: tls.clone(), ..own.configuration.clone() })).await?;
        let limits = PoolerLimits { clients: 100, users: [(ADMINISTRATOR.to_owned(), UserLimits { pool_size: 4, connections: 4, clients: 100 })].into() };
        own.pool(&pooler, &[ADMINISTRATOR], limits, tls).await
    };
    configured(None).await?;
    let distant = DistantClient::of(&own)?;
    let mut sessions = [own.login(own.port, ADMINISTRATOR, ADMINISTRATOR).await?, own.login(pooler.port, ADMINISTRATOR, ADMINISTRATOR).await?];
    distant.reaches(password, None, [true; 2]).await?;
    for _ in ["the first certificate", "the next one"] {
        let issued = generate_simple_self_signed(["127.0.0.1", "postgres", "postgres-pgbouncer"].map(str::to_owned))?;
        let chain = issued.cert.pem();
        let tls = |plaintext| Some(ServerTls { chain: chain.clone(), key: issued.signing_key.serialize_pem().into(), plaintext });
        configured(tls(BTreeSet::new())).await?;
        distant.reaches(password, Some(&chain), [true; 2]).await?;
        distant.reaches(password, None, [false; 2]).await?;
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
    const HELD: &str = "SELECT concat_ws(' ', (SELECT string_agg(extname || '=' || extversion, ' ' ORDER BY extname) FROM pg_extension), setconfig::text)
        FROM pg_database d LEFT JOIN pg_db_role_setting ON setdatabase = d.oid AND setrole = 0 WHERE datname = current_database()";
    const NEWEST: &str = "SELECT string_agg(name || '=' || default_version, ' ' ORDER BY name) FROM pg_available_extensions WHERE name IN ('citext', 'cube', 'earthdistance', 'plpgsql', 'vector')";
    const SESSION: &str = "SELECT concat_ws(' | ', current_setting('statement_timeout'), current_setting('search_path'), current_setting('hnsw.ef_search'), current_setting('temp_file_limit'),
        (SELECT extversion FROM pg_extension WHERE extname = 'citext'), cube_dim(ll_to_earth(35, 51)))";
    let app = App::new("tests")?;
    let versions = |named: &[(&str, Option<&str>)]| named.iter().map(|&(name, version)| (name.to_owned(), version.map(str::to_owned))).collect::<BTreeMap<_, _>>();
    let pinned = versions(&[("citext", Some("1.6")), ("earthdistance", None), ("vector", None)]);
    let settings = stated(&[("Statement_Timeout", "0.5min"), ("search_path", "public, \"Tiles\""), ("hnsw.ef_search", "80"), ("temp_file_limit", "15MB")]);
    let applied = app.creating(Contents { extensions: &pinned, settings: &settings, .. });
    app.reconcile(applied).await?;
    assert_eq!(app.left(applied).await?, None, "a plan of what was applied");
    let read = sqlx::query_scalar::<_, String>(SESSION).fetch_one(&mut app.login(&app.roles.writer).await?).await?;
    assert_eq!(read, "30s | public, \"Tiles\" | 80 | 15MB | 1.6 | 3", "what the app reads, with an extension that needs another");

    let before = app.value::<String>(HELD).await?;
    for (name, extensions, settings) in [
        ("absent", versions(&[("absent", None)]), settings.clone()),
        ("citext", versions(&[("citext", Some("0.1"))]), settings.clone()),
        ("transaction_isolation", pinned.clone(), with(&settings, &[("transaction_isolation", "serializable")])),
        ("hnsw.ef_search", pinned.clone(), with(&settings, &[("hnsw.ef_search", "many")])),
    ] {
        let refused = app.reconcile(app.creating(Contents { extensions: &extensions, settings: &settings, .. })).await;
        assert!(names(&refused, &[name]), "{refused:?} for {name}");
        assert_eq!(app.value::<String>(HELD).await?, before, "after refusing {name}");
    }
    app.reconcile(app.creating(Contents { extensions: &versions(&[("citext", None)]), .. })).await?;
    assert_eq!(app.value::<String>(HELD).await?, app.value::<String>(NEWEST).await?, "an unpinned extension moves to its default version and no undeclared one is dropped");

    app.server.administer(format!("ALTER DATABASE {} SET work_mem = '7MB'", app.name)).await?;
    let keeping = app.creating(Contents { undeclared_settings: UndeclaredSettings::Keep, .. });
    let kept = async || Ok::<_, sqlx::Error>(app.value::<String>(HELD).await?.ends_with("{work_mem=7MB}"));
    app.reconcile(keeping).await?;
    assert_eq!((app.left(keeping).await?, kept().await?), (None, true), "a setting nobody declared, where those stay");
    app.reconcile(app.spec()).await?;
    assert!(!kept().await?, "the same setting, where those are reset");
    Ok(())
}

#[tokio::test]
async fn every_extension_the_spatial_image_offers_installs_in_one_database() -> Result<(), Box<dyn Error>> {
    let requested = ["postgis", "pg_stat_statements", "pgactive", "pg_textsearch", "pg_cron", "pgaudit", "pg_net", "pg_tle", "pg_ivm", "vchord"];
    let installation = Installation::requested([("extensions", requested)])?;
    assert!(installation.is_spatial(), "PostGIS needs the spatial image");
    let own = OwnServer::with("postgres_spatial", installation.parameters(&BTreeMap::from([("max_worker_processes".to_owned(), 24)]))?).await?;
    own.execute(ADMINISTRATOR, &["CREATE DATABASE extensions TEMPLATE template0"]).await?;
    let mut database = own.login(own.port, ADMINISTRATOR, "extensions").await?;
    for name in sqlx::query_scalar::<_, String>("SELECT quote_ident(name) FROM pg_available_extensions ORDER BY name").fetch_all(&mut database).await? {
        let created = sqlx::raw_sql(AssertSqlSafe(format!("CREATE EXTENSION IF NOT EXISTS {name} CASCADE"))).execute(&mut database).await;
        created.map_err(|failure| format!("{name}: {failure}"))?;
    }
    let answers = "SELECT concat_ws(' ', ST_Distance(ST_MakePoint(1, 2), ST_MakePoint(4, 6)), '[2,3]'::vector <-> '[2,10]'::vector, (SELECT count(*) > 0 FROM pg_stat_statements))";
    assert_eq!(sqlx::query_scalar::<_, String>(answers).fetch_one(&mut database).await?, "5 7 t", "distances of points and vectors, and whether a preloaded library records statements");
    Ok(())
}
