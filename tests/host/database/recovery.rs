use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::Path;
use std::process::Stdio;

use bollard::models::ContainerCreateBody;
use http::Method;
use itertools::{EitherOrBoth, Itertools};
use jiff::Timestamp;
use rstest::rstest;
use secrecy::SecretString;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_deployment::continuity;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::Target;
use zirbana_deployment::record::Record;
use zirbana_deployment::worker::VARIABLE;
use zirbana_docker::{Docker, Host};
use zirbana_faults::{Fault, sweep, wire};
use zirbana_object_storage::{AccessKey, AddressingStyle, ObjectStorage};
use zirbana_placement::catalog::{Generated, ServiceEngine, instance};
use zirbana_postgres::docker::Container;
use zirbana_postgres::{Endpoints, PostgresError, Server};
use zirbana_registry::PinnedImage;

use super::server::{login, until};
use crate::support::container::published;
use crate::support::endpoint::docker_host;
use crate::support::services::{self, LocalServices, credential, decoded, endpoints};
use crate::support::shared::{self, Shared};
use crate::support::{ENGINE, home, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

const MARK: &str = "half: 50%";

const STATISTICS: &str = "SELECT concat_ws(' ', tablename, attname, null_frac, avg_width, n_distinct, most_common_vals::text, histogram_bounds::text, correlation)
    FROM pg_stats WHERE schemaname = 'Näh 5%' ORDER BY 1";

fn quoted(name: &str) -> String { format!("\"{}\"", name.replace('"', "\"\"")) }

async fn stocked(server: &Shared, name: &str) -> Result<(), Box<dyn Error>> {
    let [database, owner, reader, crew] = ["", " owner", " reader", " crew"].map(|part| quoted(&format!("{name}{part}")));
    let roles = format!(
        r#"CREATE ROLE {crew} CREATEROLE;
           CREATE ROLE {owner} LOGIN NOINHERIT CREATEDB CONNECTION LIMIT 7 PASSWORD 'held' VALID UNTIL '2031-02-03';
           CREATE ROLE {reader} BYPASSRLS;
           GRANT {crew} TO {owner} WITH ADMIN TRUE, INHERIT FALSE, SET FALSE;
           COMMENT ON ROLE {owner} IS '{MARK}';
           ALTER ROLE {reader} SET search_path = "Näh 5%", public;"#
    );
    server.administered(roles).await?;
    server.administered(format!("CREATE DATABASE {database} OWNER {owner} TEMPLATE template0 LOCALE_PROVIDER icu ICU_LOCALE 'sv-SE' ICU_RULES '&V << w <<< W' CONNECTION LIMIT 41")).await?;
    let contents = format!(
        r#"ALTER DATABASE {database} SET log_min_duration_statement = '7s';
           ALTER DATABASE {database} SET work_mem = '7MB';
           ALTER ROLE {owner} IN DATABASE {database} SET statement_timeout = '11s';
           COMMENT ON DATABASE {database} IS 'It''s 100% %I';
           REVOKE ALL ON DATABASE {database} FROM PUBLIC;
           GRANT CONNECT, TEMPORARY ON DATABASE {database} TO {reader} WITH GRANT OPTION;
           CREATE SCHEMA "Näh 5%" AUTHORIZATION {owner};
           COMMENT ON SCHEMA "Näh 5%" IS 'home of an extension';
           GRANT USAGE ON SCHEMA "Näh 5%" TO {reader};
           CREATE EXTENSION citext WITH SCHEMA "Näh 5%" VERSION '1.6';
           SELECT lo_from_bytea(4242, decode(repeat('00ff', 3000), 'hex'));
           ALTER LARGE OBJECT 4242 OWNER TO {owner};
           GRANT SELECT ON LARGE OBJECT 4242 TO {reader};
           SET ROLE {owner};
           SET search_path = "Näh 5%";
           ALTER DEFAULT PRIVILEGES IN SCHEMA "Näh 5%" GRANT INSERT ON TABLES TO {reader};
           CREATE TYPE "Größe" AS ENUM ('small', 'it''s "big"');
           CREATE DOMAIN amount AS numeric CHECK (VALUE > 0);
           CREATE FUNCTION twice(bigint) RETURNS bigint LANGUAGE sql IMMUTABLE RETURN $1 * 2;
           CREATE TABLE "Order; DROP" (
               id bigint GENERATED ALWAYS AS IDENTITY (START 40 INCREMENT 7) PRIMARY KEY,
               "E-mail" citext UNIQUE,
               size "Größe" DEFAULT 'small',
               total amount,
               doubled bigint GENERATED ALWAYS AS (twice(id)) STORED,
               lines text[],
               raw bytea
           );
           ALTER TABLE "Order; DROP" ENABLE ROW LEVEL SECURITY;
           CREATE POLICY own ON "Order; DROP" TO {reader} USING (total < 5);
           GRANT SELECT ("E-mail") ON "Order; DROP" TO {reader};
           INSERT INTO "Order; DROP" ("E-mail", size, total, lines, raw)
               SELECT format(E'Näh\t%s\\N\n@x', item), 'it''s "big"'::"Größe", item, ARRAY['a,b', NULL, ''], '\x00ff'::bytea FROM generate_series(1, 40) item;
           CREATE TABLE visit (day date NOT NULL, note text) PARTITION BY RANGE (day);
           CREATE TABLE visit_2031 PARTITION OF visit FOR VALUES FROM ('2031-01-01') TO ('2032-01-01');
           INSERT INTO visit VALUES ('2031-05-06', NULL), ('2031-05-07', '');
           CREATE MATERIALIZED VIEW daily AS SELECT size, count(*) AS orders FROM "Order; DROP" GROUP BY size;
           CREATE MATERIALIZED VIEW later AS SELECT 1 AS one WITH NO DATA;
           CREATE SEQUENCE down INCREMENT BY -3;
           SELECT nextval('down'), nextval('down');
           RESET ROLE;
           ANALYZE;
           CREATE FUNCTION refuse() RETURNS event_trigger LANGUAGE plpgsql AS $$BEGIN RAISE EXCEPTION 'this database is frozen'; END$$;
           CREATE EVENT TRIGGER frozen ON ddl_command_start EXECUTE FUNCTION refuse();"#
    );
    let mut session = PgConnection::connect_with(&server.login(name)).await?;
    sqlx::raw_sql(AssertSqlSafe(contents)).execute(&mut session).await?;
    Ok(session.close().await?)
}

async fn archived(server: &Server<'_>, database: &str) -> Result<Vec<u8>, PostgresError> {
    let mut archive = Vec::new();
    Box::pin(server.dump(database, &mut archive)).await?;
    Ok(archive)
}

async fn removed(server: &Shared, tag: &str) -> Result<(), sqlx::Error> {
    let mut administrator = PgConnection::connect_with(&server.login("postgres")).await?;
    let removals = sqlx::query_scalar::<_, String>(
        "SELECT format('DROP DATABASE %I WITH (FORCE)', datname) FROM pg_database WHERE strpos(datname, $1) > 0
         UNION ALL SELECT format('DROP ROLE %I', rolname) FROM pg_roles WHERE strpos(rolname, $1) > 0 ORDER BY 1",
    );
    for removal in removals.bind(tag).fetch_all(&mut administrator).await? {
        sqlx::raw_sql(AssertSqlSafe(removal)).execute(&mut administrator).await?;
    }
    administrator.close().await
}

// --- [OBSERVATION]

async fn contents(server: &Shared, database: &str) -> Result<String, Box<dyn Error>> { server.output(database, &["pg_dump", "--create", "--restrict-key=tests"]).await }

async fn roles(server: &Shared, database: &str) -> Result<String, Box<dyn Error>> {
    let (_, suffix) = database.rsplit_once('-').ok_or("the name has no suffix of its own")?;
    let stated = server.output("postgres", &["pg_dumpall", "--roles-only", "--no-role-passwords"]).await?;
    Ok(stated.lines().filter(|line| line.contains(suffix)).join("\n"))
}

async fn databases(pool: &PgPool, tag: &str) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT concat(oid, ' ', datname) FROM pg_database WHERE strpos(datname, $1) > 0 ORDER BY oid").bind(tag).fetch_all(pool).await
}

async fn notes(server: &Shared, database: &str) -> Result<Option<Vec<i32>>, sqlx::Error> {
    match PgConnection::connect_with(&server.login(database)).await {
        Ok(mut session) => {
            let held = sqlx::query_scalar("SELECT id FROM note ORDER BY id").fetch_all(&mut session).await?;
            session.close().await.map(|()| Some(held))
        }
        Err(sqlx::Error::Database(refusal)) if refusal.code().as_deref() == Some("3D000") => Ok(None),
        Err(other) => Err(other),
    }
}

fn differing<'text>(wanted: &'text str, held: &'text str) -> Vec<EitherOrBoth<&'text str>> {
    wanted.lines().zip_longest(held.lines()).filter(|pair| pair.as_ref().both().is_none_or(|(line, other)| line != other)).take(9).collect()
}

fn is_refused<T>(outcome: &Result<T, PostgresError>, expected: &str) -> bool { matches!(outcome, Err(PostgresError::Refused { reason, .. }) if reason.contains(expected)) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RECOVERY]

#[rstest]
#[case::quotes_and_letters(r#"It's "Näh" \ $1"#)]
#[case::format_specifiers("5% %I")]
#[case::a_connection_string("host=nowhere")]
#[tokio::test]
async fn a_database_dropped_with_its_roles_comes_back_from_its_archive_whole(#[case] title: &str) -> Result<(), Box<dyn Error>> {
    let (server, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let (direct, name) = (server.server("tests", &password), unique(title));
    let state =
        async || -> Result<[String; 3], Box<dyn Error>> { Ok([contents(&server, &name).await?, roles(&server, &name).await?, server.output(&name, &["psql", "-XqAt", "-c", STATISTICS]).await?]) };
    stocked(&server, &name).await?;
    let before = state().await?;
    let archive = archived(&direct, &name).await?;
    removed(&server, &name).await?;
    let verified = Box::pin(direct.recover(Cursor::new(archive), &name)).await?;
    assert_eq!((verified.rows, verified.large_objects, verified.changed), (42, 1, Vec::new()), "rows, large objects and differences of {name}");
    for (wanted, held) in before.iter().zip(&state().await?) {
        assert_eq!(differing(wanted, held), [], "what the programs of PostgreSQL read of {name}");
    }
    let passwords = sqlx::query_scalar::<_, i64>("SELECT count(rolpassword) FROM pg_authid WHERE strpos(rolname, $1) > 0").bind(&name).fetch_one(&server.connected("postgres")).await?;
    assert_eq!(passwords, 0, "roles that came back with a password");
    Ok(removed(&server, &name).await?)
}

#[rstest]
#[tokio::test]
async fn a_recovery_cut_at_any_step_names_no_partial_database_and_its_repeat_starts_over(#[values(Fault::Unanswered, Fault::KilledAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let (server, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let (direct, pool, source) = (server.server("tests", &password), server.connected("postgres"), unique("cut"));
    stocked(&server, &source).await?;
    let (archive, before, standing) = (archived(&direct, &source).await?, contents(&server, &source).await?, databases(&pool, &source).await?);
    let (engine, upstream) = (docker_host()?, format!("127.0.0.1:{}", server.port));
    let engine = Path::new(engine.trim_start_matches("unix://"));
    let swept = sweep(fault, 8, async |line| {
        let (folder, target) = (home()?, unique(&source));
        server.administered(format!("CREATE ROLE {} SUPERUSER LOGIN PASSWORD '{}'", quoted(&target), shared::PASSWORD)).await?;
        let socket = folder.path().join("docker.sock");
        let _commands = wire::http(&socket, engine, line, |method| *method != Method::GET && *method != Method::HEAD)?;
        let (port, _answers) = wire::postgres(upstream.clone(), line).await?;
        let docker = Docker::connect(Host::socket(&socket))?;
        let container = direct.endpoints.container.map(|held| Container { docker: &docker, ..held });
        let cut = Server { endpoints: Endpoints { server: NonZero::new(port).ok_or("the wire has no port")?, administrator: &target, container, ..direct.endpoints }, ..direct };
        let ended = line.until_killed(Box::pin(cut.recover(Cursor::new(archive.clone()), &target))).await;
        until(&pool, format!("NOT EXISTS (SELECT FROM pg_stat_activity WHERE application_name <> '' AND strpos(concat_ws(' ', usename, datname, query), '{target}') > 0)")).await?;

        let is_named = sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT FROM pg_database WHERE datname = $1)").bind(&target).fetch_one(&pool).await?;
        let repeated = Box::pin(direct.recover(Cursor::new(archive.clone()), &target)).await;
        let is_settled = matches!((&ended, is_named, &repeated), (_, true, Err(PostgresError::Refused { .. })) | (Some(Err(_)) | None, false, Ok(_)));
        assert!(is_settled, "{line}: {ended:?}, {target} exists: {is_named}, and its repeat answered {repeated:?}");
        assert_eq!(differing(&before, &contents(&server, &target).await?.replace(&target, &source)), [], "the recovered database, {line}");
        removed(&server, &target).await?;
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    assert_eq!(databases(&pool, &source).await?, standing, "databases beside the source");
    assert_eq!(differing(&before, &contents(&server, &source).await?), [], "the source");
    Ok(removed(&server, &source).await?)
}

#[tokio::test]
async fn two_recoveries_to_one_name_restore_it_once() -> Result<(), Box<dyn Error>> {
    let (server, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let (direct, source) = (server.server("tests", &password), unique("rival"));
    let target = unique(&source);
    stocked(&server, &source).await?;
    let (archive, before) = (archived(&direct, &source).await?, contents(&server, &source).await?);
    let recovering = || Box::pin(direct.recover(Cursor::new(archive.clone()), &target));
    let (first, second) = tokio::join!(recovering(), recovering());
    let is_once = matches!((&first, &second), (Ok(_), Err(PostgresError::Refused { .. })) | (Err(PostgresError::Refused { .. }), Ok(_)));
    assert!(is_once, "{first:?} beside {second:?}");
    assert_eq!(differing(&before, &contents(&server, &target).await?.replace(&target, &source)), [], "the database both asked for");
    Ok(removed(&server, &source).await?)
}

#[rstest]
#[case::a_name_that_exists(0, MARK, "already exists")]
#[case::a_name_one_byte_too_long(53, MARK, "shorter name")]
#[case::a_role_another_owner_manages(30, r#"{"owner":"another"}"#, "another owner")]
#[tokio::test]
async fn a_refused_recovery_leaves_the_server_as_it_was(#[case] length: usize, #[case] mark: &str, #[case] expected: &str) -> Result<(), Box<dyn Error>> {
    let (server, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let (direct, pool, source) = (server.server("tests", &password), server.connected("postgres"), unique("refused"));
    stocked(&server, &source).await?;
    let archive = archived(&direct, &source).await?;
    server.administered(format!("COMMENT ON ROLE {} IS '{mark}'", quoted(&format!("{source} owner")))).await?;
    let state = async || -> Result<_, Box<dyn Error>> { Ok((databases(&pool, &source).await?, roles(&server, &source).await?, contents(&server, &source).await?)) };
    let (names, accounts, before) = state().await?;
    let target = format!("{source:_<length$}");
    let answer = Box::pin(direct.recover(Cursor::new(archive), &target)).await;
    assert!(is_refused(&answer, expected), "{answer:?} for {target}");
    let (left, held, after) = state().await?;
    assert_eq!((left, held, differing(&before, &after)), (names, accounts, Vec::new()), "databases, roles and the source after {answer:?}");
    Ok(removed(&server, &source).await?)
}

// --- [SWITCH]

#[tokio::test]
async fn a_switch_exchanges_both_names_or_neither_and_keeps_the_writes_its_archive_lacks() -> Result<(), Box<dyn Error>> {
    let (server, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let (direct, pool, serving) = (server.server("tests", &password), server.connected("postgres"), unique("switch"));
    let [copy, former] = ["copy", "former"].map(|part| format!("{serving} {part}"));
    let held = async || -> Result<_, sqlx::Error> { Ok([notes(&server, &copy).await?, notes(&server, &serving).await?, notes(&server, &former).await?]) };
    server.administered(format!("CREATE DATABASE {}", quoted(&serving))).await?;
    let mut writer = PgConnection::connect_with(&server.login(&serving)).await?;
    sqlx::raw_sql("CREATE TABLE note (id int); INSERT INTO note VALUES (1)").execute(&mut writer).await?;
    let archive = archived(&direct, &serving).await?;
    sqlx::raw_sql("INSERT INTO note VALUES (2)").execute(&mut writer).await?;
    Box::pin(direct.recover(Cursor::new(archive), &copy)).await?;
    let before = [Some(vec![1]), Some(vec![1, 2]), None];
    assert_eq!(held().await?, before, "the copy, the serving database and the former name");

    let mut blocker = pool.begin().await?;
    sqlx::raw_sql(AssertSqlSafe(format!("COMMENT ON DATABASE {} IS 'locked'", quoted(&copy)))).execute(&mut *blocker).await?;
    let waiting = format!("FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND starts_with(query, 'ALTER DATABASE {}')", quoted(&serving));
    let ending = async {
        until(&pool, format!("EXISTS (SELECT {waiting})")).await?;
        Ok::<_, Box<dyn Error>>(sqlx::raw_sql(AssertSqlSafe(format!("SELECT pg_terminate_backend(pid) {waiting}"))).execute(&pool).await.map(drop)?)
    };
    let (cut, ended) = tokio::join!(Box::pin(direct.switch(&copy, &serving, &former)), ending);
    ended?;
    blocker.rollback().await?;
    assert_eq!(cut.as_ref().err().and_then(PostgresError::code), Some("57P01"), "{cut:?} for a session ended between its renames");
    assert_eq!(held().await?, before, "names after the cut");

    let sessions = [PgConnection::connect_with(&server.login(&serving)).await?, PgConnection::connect_with(&server.login(&copy)).await?];
    Box::pin(direct.switch(&copy, &serving, &former)).await?;
    drop((writer, sessions));
    let after = [None, Some(vec![1]), Some(vec![1, 2])];
    assert_eq!(held().await?, after, "names after a switch with a session on each database");
    let repeated = Box::pin(direct.switch(&copy, &serving, &former)).await;
    assert!(is_refused(&repeated, &format!("{serving}, {former}")), "{repeated:?} names what the server holds");
    assert_eq!(held().await?, after, "names after a repeat");
    Ok(removed(&server, &serving).await?)
}

#[rstest]
#[case::followed_by_a_slot(
    "SELECT pg_create_logical_replication_slot(translate('<name>', '-', '_'), 'pgoutput')",
    "SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots WHERE database = current_database()",
    "replication slot"
)]
#[case::following_a_publisher(
    "CREATE SUBSCRIPTION follower CONNECTION 'host=publisher.invalid' PUBLICATION orders WITH (connect = false, slot_name = NONE)",
    "DROP SUBSCRIPTION follower",
    "subscription follower"
)]
#[case::without_its_copy(r#"DROP DATABASE "<name> copy""#, "SELECT 1", "to exist")]
#[case::with_its_third_name_taken(r#"CREATE DATABASE "<name> former""#, "SELECT 1", "to be free")]
#[tokio::test]
async fn a_refused_switch_renames_nothing(#[case] obstacle: &str, #[case] removal: &str, #[case] expected: &str) -> Result<(), Box<dyn Error>> {
    let (server, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let (direct, pool, serving) = (server.server("tests", &password), server.connected("postgres"), unique("kept"));
    let [copy, former] = ["copy", "former"].map(|part| format!("{serving} {part}"));
    for name in [&serving, &copy] {
        server.administered(format!("CREATE DATABASE {}", quoted(name))).await?;
    }
    let app = server.connected(&serving);
    sqlx::raw_sql(AssertSqlSafe(obstacle.replace("<name>", &serving))).execute(&app).await?;
    let before = databases(&pool, &serving).await?;
    let answer = Box::pin(direct.switch(&copy, &serving, &former)).await;
    assert!(is_refused(&answer, expected), "{answer:?} after {obstacle}");
    assert_eq!(databases(&pool, &serving).await?, before, "databases after {obstacle}");
    sqlx::raw_sql(AssertSqlSafe(removal.to_owned())).execute(&app).await?;
    Ok(removed(&server, &serving).await?)
}

// --- [DEPLOYMENT]

const KEY: AccessKey<'static> = AccessKey { id: "archive", secret: "archive-secret", session_token: None };

async fn bucket(case: &LocalServices) -> Result<(String, ObjectStorage), Box<dyn Error>> {
    let image = ServiceEngine::Seaweedfs.image();
    let image = PinnedImage::new(&image.reference, image.digest.clone(), None);
    case.docker.acquire(&image, None).await?;
    let body = ContainerCreateBody {
        image: Some(image.reference),
        cmd: Some(["server", "-s3"].map(str::to_owned).into()),
        env: Some(vec![format!("AWS_ACCESS_KEY_ID={}", KEY.id), format!("AWS_SECRET_ACCESS_KEY={}", KEY.secret)]),
        ..ContainerCreateBody::default()
    };
    let endpoint = format!("http://{}", published(&case.docker, "host-archive-store", 8333, body).await?);
    let storage = ObjectStorage::compatible(&endpoint, "us-east-1", KEY, AddressingStyle::Path);
    let answering = async {
        while storage.s3().create_bucket().bucket("archives").send().await.is_err() {
            sleep(Duration::from_millis(100)).await;
        }
    };
    timeout(Duration::from_mins(1), answering).await?;
    Ok((endpoint, storage))
}

#[tokio::test]
async fn a_timer_with_nothing_but_its_variable_archives_a_deployed_database_that_comes_back_with_its_latest_rows() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-recovery").await?;
    let document = case.document(&json!({"docs": {"db": {"postgres": {"extensions": ["pg_cron"]}}}}), &services::shared(ResourceKind::Postgres, &[]));
    case.apply_document(&document).await?;
    let (held, name) = (case.stored(ServiceKind::RelationalDatabase).await?, instance(ServiceKind::RelationalDatabase));
    let (address, password) = (endpoints(&held)?, credential(&held, "docs_db", Generated::Password)?);
    let mut app = login(address.server, "docs_db", password, "docs_db").await?;
    sqlx::raw_sql("CREATE TABLE note (id int PRIMARY KEY); INSERT INTO note SELECT generate_series(1, 37)").execute(&mut app).await?;

    let (endpoint, storage) = bucket(&case).await?;
    let environment = case.project.name.strip_prefix(&format!("{}.", case.backend)).ok_or("the project names no environment")?;
    let scheduled = json!({"archive": {
        "backend": case.backend, "environment": environment,
        "store": {"s3Compatible": {"bucket": "archives", "endpoint": endpoint, "region": "us-east-1"}},
        "schedule": {"every": "5m", "keep": 1},
        "databases": [{"instance": name, "name": "docs_db"}],
        "record": Record { instances: BTreeMap::from([(name.clone(), held.clone())]) },
        "credentials": {"S3_ACCESS_KEY_ID": KEY.id, "S3_SECRET_ACCESS_KEY": KEY.secret},
    }});
    let elapsed = async || -> Result<String, Box<dyn Error>> {
        let mut engine = Command::new(ENGINE);
        engine.args(["internal", "maintain"]).env_clear().env(VARIABLE, scheduled.to_string()).stdin(Stdio::null()).kill_on_drop(true);
        let output = timeout(Duration::from_mins(2), engine.output()).await??;
        output.status.success().ok_or_else(|| String::from_utf8_lossy(&output.stderr).into_owned())?;
        Ok(String::from_utf8(output.stdout)?.split_whitespace().nth(1).ok_or("the archive has no identity")?.to_owned())
    };
    elapsed().await?;
    sqlx::raw_sql("INSERT INTO note VALUES (38)").execute(&mut app).await?;
    let latest = elapsed().await?;
    app.close().await?;
    let kept = storage.list_objects("archives", &format!("{}/{environment}/backups/", case.backend)).await?;
    let keys = kept.iter().filter_map(|object| Some(object.key()?.to_owned())).collect::<Vec<_>>();
    let [key] = keys.as_slice() else { return Err(format!("{keys:?} where the schedule keeps one archive").into()) };
    assert!(key.ends_with(&latest), "{key} stays, where the latest archive is {latest}");
    let archive = storage.s3().get_object().bucket("archives").key(key).send().await?.body.collect().await?.into_bytes();

    let container = Some(Container { docker: &case.docker, project: &case.project, name: name.as_ref() });
    let server = Server { endpoints: Endpoints { container, ..address }, owner: "tests", concurrency: const { NonZero::new(4).unwrap() }, .. };
    let administrator = PgPoolOptions::new().max_connections(1).connect_lazy_with(address.options("postgres")?);
    let changed = async |statement: &'static str| -> Result<(), sqlx::Error> {
        sqlx::raw_sql(statement).execute(&administrator).await?;
        sqlx::raw_sql("SELECT pg_reload_conf()").execute(&administrator).await.map(drop)
    };
    let recovering = || Box::pin(server.recover(Cursor::new(archive.clone()), "docs_restored"));
    for (obstacle, condition, removal, expected) in [
        ("ALTER SYSTEM SET max_wal_size = '2000TB'", "current_setting('max_wal_size') = '2000TB'", "ALTER SYSTEM RESET max_wal_size", "bytes free"),
        ("CREATE DATABASE contrib_regression", "EXISTS (SELECT FROM pg_database WHERE datname = 'contrib_regression')", "DROP DATABASE contrib_regression", "contrib_regression"),
    ] {
        changed(obstacle).await?;
        until(&administrator, condition).await?;
        let before = databases(&administrator, "").await?;
        let answer = recovering().await;
        assert!(is_refused(&answer, expected), "{answer:?} after {obstacle}");
        assert_eq!(databases(&administrator, "").await?, before, "databases after {obstacle}");
        changed(removal).await?;
        until(&administrator, format!("NOT ({condition})")).await?;
    }
    assert_eq!(recovering().await?.changed, [], "what differs beside the data");
    let mut restored = login(address.server, "docs_db", password, "docs_restored").await?;
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note").fetch_one(&mut restored).await?, 38, "rows its app reads in the recovered database");
    restored.close().await?;

    let run = Run::new("restore", Timestamp::now());
    let rehearsed = Box::pin(continuity::recover(&run, &decoded(&document)?, &Target::Local, &case.host, &"app:docs/database:db".parse()?)).await?.restored;
    assert_eq!((rehearsed.rows, rehearsed.changed), (38, Vec::new()), "rows and differences in a disposable server");
    Ok(())
}
