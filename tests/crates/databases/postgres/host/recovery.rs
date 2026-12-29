use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::Cursor;

use futures::future::join_all;
use itertools::{EitherOrBoth, Itertools};
use rstest::rstest;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgExecutor};
use tempfile::TempDir;
use tokio::time::Instant;
use zirbana_docker::{Docker, Host};
use zirbana_faults::{Fault, sweep, wire};
use zirbana_postgres::backup::VerifiedRestore;
use zirbana_postgres::docker::{Container, Identity, rehearse};
use zirbana_postgres::{Hosting, PostgresError, Server};
use zirbana_postgres_tests::{OwnServer, PASSWORD, SharedServer, image, unique, until};

use super::settings::stated;

// --- [VALUES] --------------------------------------------------------------------------

const HELD: &str = r#"pg_dump --create --restrict-key=tests && psql -XqAt --command="$0""#;

const STATISTICS: &str = "SELECT concat_ws(' ', tablename, attname, null_frac, avg_width, n_distinct, most_common_vals::text, histogram_bounds::text, correlation)
    FROM pg_stats WHERE schemaname = 'Näh 5%' ORDER BY 1";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Change {
    Recover { length: usize },
    Switch,
}

struct Stock {
    server: SharedServer,
    password: SecretString,
    source: String,
    tag: String,
    archive: Vec<u8>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn quoted(name: &str) -> String { format!("\"{}\"", name.replace('"', "\"\"")) }

impl Stock {
    async fn new(title: &str) -> Result<Self, Box<dyn Error>> {
        let (server, tag) = (SharedServer::of_this_run()?, unique(""));
        let source = format!("{title}{tag}");
        let [database, owner, reader, crew] = ["", " owner", " reader", " crew"].map(|part| quoted(&format!("{source}{part}")));
        let roles = format!(
            r#"CREATE ROLE {crew} CREATEROLE;
               CREATE ROLE {owner} LOGIN NOINHERIT CREATEDB CONNECTION LIMIT 7 PASSWORD 'held' VALID UNTIL '2031-02-03';
               CREATE ROLE {reader} BYPASSRLS;
               GRANT {crew} TO {owner} WITH ADMIN TRUE, INHERIT FALSE, SET FALSE;
               COMMENT ON ROLE {owner} IS 'half: 50%';
               ALTER ROLE {reader} SET search_path = "Näh 5%", public;"#
        );
        server.administer(roles).await?;
        server.administer(format!("CREATE DATABASE {database} OWNER {owner} TEMPLATE template0 LOCALE_PROVIDER icu ICU_LOCALE 'sv-SE' ICU_RULES '&V << w <<< W' CONNECTION LIMIT 41")).await?;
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
               CREATE TABLE "Order; DROP" (id bigint GENERATED ALWAYS AS IDENTITY (START 40 INCREMENT 7) PRIMARY KEY, "E-mail" citext UNIQUE, size text DEFAULT 'small');
               ALTER TABLE "Order; DROP" ENABLE ROW LEVEL SECURITY;
               CREATE POLICY own ON "Order; DROP" TO {reader} USING (size = 'small');
               INSERT INTO "Order; DROP" ("E-mail") SELECT format(E'Näh\t%s\\N\n@x', item) FROM generate_series(1, 40) item;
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
        let mut session = PgConnection::connect_with(&server.login(&source)).await?;
        sqlx::raw_sql(AssertSqlSafe(contents)).execute(&mut session).await?;
        session.close().await?;
        let (password, mut archive) = (SecretString::from(PASSWORD), Vec::new());
        Box::pin(server.server("tests", &password).dump(&source, &mut archive)).await?;
        Ok(Self { server, password, source, tag, archive })
    }

    const fn direct(&self) -> Server<'_> { self.server.server("tests", &self.password) }

    async fn recover(&self, target: &str) -> Result<VerifiedRestore, PostgresError> { Box::pin(self.direct().recover(Cursor::new(self.archive.clone()), target)).await }

    async fn standing(&self, tag: &str) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
        let roles = self.server.output("postgres", &["pg_dumpall", "--roles-only", "--no-role-passwords"]).await?;
        let roles = (String::new(), roles.lines().filter(|line| line.contains(tag)).join("\n"));
        let names = databases(&self.server.connect("postgres"), tag).await?;
        let held = names.into_iter().map(async |name| {
            let text = self.server.output(&name, &["sh", "-c", HELD, STATISTICS]).await?.replace(&name, &self.source);
            Ok::<_, Box<dyn Error>>((name, text))
        });
        join_all(held).await.into_iter().chain([Ok(roles)]).collect::<Result<_, _>>()
    }

    async fn stands(&self, tag: &str, wanted: &BTreeMap<String, String>, when: &str) -> Result<(), Box<dyn Error>> {
        let found = self.standing(tag).await?;
        let [stated, held] = [wanted, &found].map(|standing| standing.iter().flat_map(|(name, text)| text.lines().map(move |line| (name, line))));
        let differing = stated.zip_longest(held).filter(|pair| pair.as_ref().both().is_none_or(|(line, other)| line != other)).take(9).collect::<Vec<EitherOrBoth<_>>>();
        assert_eq!(differing, [], "names and what they hold, {when}");
        Ok(())
    }

    async fn removed(&self, tag: &str) -> Result<(), sqlx::Error> {
        let mut administrator = PgConnection::connect_with(&self.server.login("postgres")).await?;
        let removals = sqlx::query_scalar::<_, String>(
            "SELECT format('DROP DATABASE %I WITH (FORCE)', datname) FROM pg_database WHERE strpos(datname, $1) > 0
             UNION ALL SELECT format('DROP ROLE %I', rolname) FROM pg_roles WHERE strpos(rolname, $1) > 0 ORDER BY 1",
        );
        for removal in removals.bind(tag).fetch_all(&mut administrator).await? {
            sqlx::raw_sql(AssertSqlSafe(removal)).execute(&mut administrator).await?;
        }
        administrator.close().await
    }
}

async fn databases(executor: impl PgExecutor<'_>, tag: &str) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT datname::text FROM pg_database WHERE strpos(datname, $1) > 0 ORDER BY 1").bind(tag).fetch_all(executor).await
}

fn renamed(before: &BTreeMap<String, String>, names: &[(&str, &str)]) -> BTreeMap<String, String> {
    names.iter().chain(&[("", "")]).filter_map(|&(name, former)| Some((name.to_owned(), before.get(former)?.clone()))).collect()
}

async fn comes_back_whole(title: &str) -> Result<(), Box<dyn Error>> {
    let stock = Stock::new(title).await?;
    let before = stock.standing(&stock.tag).await?;
    stock.removed(&stock.tag).await?;
    let verified = stock.recover(&stock.source).await?;
    assert_eq!((verified.rows, verified.large_objects, verified.changed), (42, 1, Vec::new()), "rows, large objects and differences of {title}");
    stock.stands(&stock.tag, &before, "back from the archive").await?;
    let passwords = "SELECT count(rolpassword) FROM pg_authid WHERE strpos(rolname, $1) > 0";
    let passwords = sqlx::query_scalar::<_, i64>(passwords).bind(&stock.tag).fetch_one(&stock.server.connect("postgres")).await?;
    assert_eq!(passwords, 0, "roles that came back with a password");
    Ok(stock.removed(&stock.tag).await?)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [NAMES]

#[tokio::test]
async fn a_database_dropped_with_its_roles_comes_back_from_its_archive_whole() -> Result<(), Box<dyn Error>> { comes_back_whole(r#"It's "Näh" \ $1"#).await }

#[tokio::test]
async fn an_archive_taken_while_an_app_draws_numbers_comes_back() -> Result<(), Box<dyn Error>> {
    let (server, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let (pool, direct, mut archive) = (server.pool("busy").await?, server.server("tests", &password), Vec::new());
    sqlx::raw_sql("CREATE SEQUENCE ticket; CREATE TABLE note AS SELECT generate_series(1, 37) AS id").execute(&pool).await?;
    let source = sqlx::query_scalar::<_, String>("SELECT current_database()::text").fetch_one(&pool).await?;
    let drawing = async {
        loop {
            if let Err(stopped) = sqlx::raw_sql("SELECT count(nextval('ticket')) FROM generate_series(1, 1000)").execute(&pool).await {
                break stopped;
            }
        }
    };
    tokio::select! {
        stopped = drawing => return Err(stopped.into()),
        captured = Box::pin(direct.dump(&source, &mut archive)) => drop(captured?),
    }
    let target = format!("{source}_copy");
    let restored = Box::pin(direct.recover(Cursor::new(archive), &target)).await?;
    assert_eq!((restored.rows, restored.changed), (37, Vec::new()), "rows and differences");
    server.administer(format!("DROP DATABASE {target} WITH (FORCE)")).await?;
    Ok(server.drop_database(&pool).await?)
}

#[rstest]
#[tokio::test]
async fn a_recovery_cut_at_any_step_names_no_partial_database_and_its_repeat_starts_over(#[values(Fault::Unanswered, Fault::KilledAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let stock = Stock::new("cut").await?;
    let (Stock { server, source, tag, archive, .. }, direct, pool, before) = (&stock, stock.direct(), stock.server.connect("postgres"), stock.standing(&stock.tag).await?);
    let (container, upstream) = (direct.hosting.container().ok_or("the server has no container")?, format!("127.0.0.1:{}", server.port));
    let engine = container.docker.host().local_socket().ok_or("Docker has no local socket")?;
    let swept = sweep(fault, 8, async |line| {
        let (folder, target) = (TempDir::new_in("/tmp")?, unique(source));
        server.administer(format!("CREATE ROLE {} SUPERUSER LOGIN PASSWORD '{PASSWORD}'", quoted(&target))).await?;
        let opened = before.clone().into_iter().chain(stock.standing(&target).await?).collect();
        let socket = folder.path().join("docker.sock");
        let _commands = wire::http(&socket, engine, line, |method, _| !method.is_safe())?;
        let (port, _answers) = wire::postgres(upstream.clone(), line).await?;
        let docker = Docker::connect(Host::socket(&socket))?;
        let cut = Server {
            administrator: zirbana_postgres::Connection { port: NonZero::new(port).ok_or("the wire has no port")?, user: &target, ..direct.administrator },
            hosting: Hosting::SelfHosted { pooler: None, former_administrator: None, container: Some(Container { docker: &docker, ..container }) },
            ..direct
        };
        let ended = line.until_killed(Box::pin(cut.recover(Cursor::new(archive.clone()), &target))).await;
        until(&pool, format!("NOT EXISTS (SELECT FROM pg_stat_activity WHERE application_name <> '' AND strpos(concat_ws(' ', usename, datname, query), '{target}') > 0)")).await?;

        let is_named = databases(&pool, &target).await?.contains(&target);
        let repeated = stock.recover(&target).await;
        let is_settled = matches!((&ended, is_named, &repeated), (_, true, Err(PostgresError::Refused { .. })) | (Some(Err(_)) | None, false, Ok(_)));
        assert!(is_settled, "{line}: {ended:?}, {target} exists: {is_named}, and its repeat answered {repeated:?}");
        stock.stands(&target, &renamed(&opened, &[(&target, source)]), &format!("after its repeat, {line}")).await?;
        Ok::<_, Box<dyn Error>>(stock.removed(&target).await?)
    });
    swept.await.map_err(|broken| broken.to_string())?;
    stock.stands(tag, &before, "after every cut").await?;
    Ok(stock.removed(tag).await?)
}

#[tokio::test]
async fn a_role_that_sorts_in_a_tablespace_comes_back_where_that_tablespace_is_missing() -> Result<(), Box<dyn Error>> {
    let (server, password, role) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), quoted(&unique("sorter")));
    let (direct, source, mut archive) = (server.server("tests", &password), server.create_database("sorted").await?, Vec::new());
    let mut administrator = PgConnection::connect_with(&server.login("postgres")).await?;
    let settings = format!("CREATE ROLE {role}; ALTER ROLE {role} SET temp_tablespaces = {role}; ALTER ROLE {role} IN DATABASE {source} SET temp_tablespaces = {role}");
    for statement in ["SET allow_in_place_tablespaces = on", &format!("CREATE TABLESPACE {role} LOCATION ''"), &settings] {
        sqlx::raw_sql(AssertSqlSafe(statement.to_owned())).execute(&mut administrator).await?;
    }
    let snapshot = Box::pin(direct.dump(&source, &mut archive)).await?;
    let container = direct.hosting.container().ok_or("the server has no container")?;
    let rehearsed = Box::pin(rehearse(container.docker, &container.project.namespace, &snapshot.image, &snapshot, Cursor::new(archive))).await;
    for removal in [format!("DROP DATABASE {source}"), format!("DROP ROLE {role}"), format!("DROP TABLESPACE {role}")] {
        sqlx::raw_sql(AssertSqlSafe(removal)).execute(&mut administrator).await?;
    }
    assert_eq!(rehearsed?.changed, []);
    Ok(())
}

#[tokio::test]
async fn a_switch_on_the_wrong_cluster_leaves_both_databases_in_place() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let direct = shared.server("tests", &password);
    let (live, copy) = (shared.create_database("serving").await?, shared.create_database("restored").await?);
    let former = format!("{live}_former");
    let names = [live.as_str(), copy.as_str(), former.as_str()];
    let identities = async || Ok::<_, PostgresError>(direct.database_copies(&names).await?.into_iter().map(|(name, database)| (name, database.identity)).collect::<BTreeMap<_, _>>());
    let before = identities().await?;
    let previous = *before.get(&live).ok_or("missing live database")?;
    let restored = *before.get(&copy).ok_or("missing restored database")?;
    let actual = previous.system;
    let recorded = actual ^ 1;
    let server = Server { system: Some(recorded), ..direct };
    let callback = server
        .with_cluster(&live, Some(actual), async |connection| {
            sqlx::raw_sql("CREATE TABLE misplaced (id int)").execute(connection).await?;
            Ok(())
        })
        .await;
    let maintenance = server.rebuild_indexes(&copy, &[]).await;
    let untouched = direct.with_cluster(&live, None, async |connection| Ok(sqlx::query_scalar::<_, bool>("SELECT to_regclass('misplaced') IS NULL").fetch_one(connection).await?)).await?;
    let missing = server.database_copies(&[&former]).await;
    let switch = Box::pin(server.switch(&copy, &live, &former)).await;
    let replace = Box::pin(server.replace((&copy, restored.oid), (&live, previous), &former, None)).await;
    let discard = direct.discard_recovery(&copy, Identity { system: recorded, ..restored }).await;
    let after = identities().await?;
    for name in after.keys() {
        shared.administer(format!("DROP DATABASE {}", quoted(name))).await?;
    }
    assert_matches!(missing, Err(PostgresError::ClusterMismatch { expected, found }) if (expected, found) == (recorded, actual));
    assert!(untouched);
    for result in [callback, maintenance, switch, replace, discard] {
        assert_matches!(result, Err(PostgresError::ClusterMismatch { expected, found }) if (expected, found) == (recorded, actual));
    }
    assert_eq!(after, before);
    Ok(())
}

#[tokio::test]
async fn two_recoveries_make_one_copy_and_a_switch_exchanges_both_names_or_neither() -> Result<(), Box<dyn Error>> {
    let stock = Stock::new("switch").await?;
    let (Stock { server, source, tag, .. }, direct, pool) = (&stock, stock.direct(), stock.server.connect("postgres"));
    let [copy, former] = ["copy", "former"].map(|part| format!("{source} {part}"));
    let whole = stock.standing(tag).await?;
    let (first, second) = tokio::join!(stock.recover(&copy), stock.recover(&copy));
    let is_once = matches!((&first, &second), (Ok(_), Err(PostgresError::Refused { .. })) | (Err(PostgresError::Refused { .. }), Ok(_)));
    assert!(is_once, "{first:?} beside {second:?}");
    stock.stands(tag, &renamed(&whole, &[(source, source), (&copy, source)]), "after both").await?;
    let mut writer = PgConnection::connect_with(&server.login(source)).await?;
    sqlx::raw_sql(r#"INSERT INTO "Näh 5%".visit VALUES ('2031-05-08', 'late')"#).execute(&mut writer).await?;
    let before = stock.standing(tag).await?;

    let mut blocker = pool.begin().await?;
    sqlx::raw_sql(AssertSqlSafe(format!("COMMENT ON DATABASE {} IS 'locked'", quoted(&copy)))).execute(&mut *blocker).await?;
    let waiting = format!("FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND starts_with(query, 'ALTER DATABASE {}')", quoted(source));
    let ending = async {
        until(&pool, format!("EXISTS (SELECT {waiting})")).await?;
        Ok::<_, Box<dyn Error>>(server.administer(format!("SELECT pg_terminate_backend(pid) {waiting}")).await?)
    };
    let (cut, ended) = tokio::join!(Box::pin(direct.switch(&copy, source, &former)), ending);
    ended?;
    blocker.rollback().await?;
    assert_eq!(cut.as_ref().err().and_then(PostgresError::code), Some("57P01"), "{cut:?} for a session ended between its renames");
    stock.stands(tag, &before, "after a cut between the renames").await?;

    let sessions = [PgConnection::connect_with(&server.login(source)).await?, PgConnection::connect_with(&server.login(&copy)).await?];
    Box::pin(direct.switch(&copy, source, &former)).await?;
    drop((writer, sessions));
    let after = renamed(&before, &[(source, &copy), (&former, source)]);
    stock.stands(tag, &after, "after a switch with a session on each database").await?;
    let repeated = Box::pin(direct.switch(&copy, source, &former)).await;
    assert_matches!(repeated, Err(PostgresError::Refused { .. }));
    stock.stands(tag, &after, "after a repeat").await?;
    Ok(stock.removed(tag).await?)
}

#[tokio::test]
async fn a_recovery_starts_over_after_the_server_died_while_it_created_the_database() -> Result<(), Box<dyn Error>> {
    let (server, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let (direct, source, mut archive) = (server.server("tests", &password), server.create_database("source").await?, Vec::new());
    let copy = format!("{source}_copy");
    Box::pin(direct.dump(&source, &mut archive)).await?;
    Box::pin(direct.recover(Cursor::new(archive.clone()), &copy)).await?;
    let oid = direct.database_copies(&[&copy]).await?.remove(&copy).ok_or("the server has no copy")?.identity.oid;
    for left in [format!("DROP DATABASE {copy}"), format!("COPY (SELECT) TO PROGRAM 'mkdir base/{oid}'")] {
        server.administer(left).await?;
    }
    let repeated = Box::pin(direct.recover(Cursor::new(archive), &copy)).await;
    for removal in [format!("COPY (SELECT) TO PROGRAM 'rmdir base/{oid}'"), format!("DROP DATABASE IF EXISTS {copy}"), format!("DROP DATABASE {source}")] {
        server.administer(removal).await?;
    }
    repeated.map(drop).map_err(Into::into)
}

#[rstest]
#[case::recovery_to_a_name_that_exists("SELECT 1", Change::Recover { length: 0 })]
#[case::recovery_to_a_name_one_byte_too_long("SELECT 1", Change::Recover { length: 53 })]
#[case::recovery_to_a_role_another_owner_manages(r#"COMMENT ON ROLE "<name> owner" IS 'another'"#, Change::Recover { length: 30 })]
#[case::switch_of_a_database_a_slot_follows("SELECT pg_create_logical_replication_slot(translate('<name>', '-', '_'), 'pgoutput')", Change::Switch)]
#[case::switch_of_a_database_that_follows_a_publisher("CREATE SUBSCRIPTION follower CONNECTION 'host=publisher.invalid' PUBLICATION orders WITH (connect = false, slot_name = NONE)", Change::Switch)]
#[case::switch_without_its_copy(r#"DROP DATABASE "<name> copy""#, Change::Switch)]
#[case::switch_with_its_third_name_taken(r#"CREATE DATABASE "<name> former""#, Change::Switch)]
#[tokio::test]
async fn a_refused_change_leaves_every_name_and_what_it_holds(#[case] obstacle: &str, #[case] change: Change) -> Result<(), Box<dyn Error>> {
    let stock = Stock::new("kept").await?;
    let Stock { server, source, tag, .. } = &stock;
    let [copy, former] = ["copy", "former"].map(|part| format!("{source} {part}"));
    server.administer(format!("CREATE DATABASE {}", quoted(&copy))).await?;
    let mut session = PgConnection::connect_with(&server.login(source).options([("event_triggers", "off")])).await?;
    sqlx::raw_sql(AssertSqlSafe(obstacle.replace("<name>", source))).execute(&mut session).await?;
    let before = stock.standing(tag).await?;
    let answer = match change {
        Change::Recover { length } => stock.recover(&format!("{source:_<length$}")).await.map(drop),
        Change::Switch => Box::pin(stock.direct().switch(&copy, source, &former)).await,
    };
    assert_matches!(answer, Err(PostgresError::Refused { .. }), "after {obstacle}");
    stock.stands(tag, &before, "after a refusal").await?;
    sqlx::raw_sql("DROP SUBSCRIPTION IF EXISTS follower").execute(&mut session).await?;
    Ok(stock.removed(tag).await?)
}

#[tokio::test]
async fn an_archive_of_another_owner_comes_back_with_the_roles_its_server_has() -> Result<(), Box<dyn Error>> {
    let (server, password, role) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), quoted(&unique("writer")));
    let (direct, source, mut archive) = (server.server("tests", &password), server.create_database("origin").await?, Vec::new());
    let owned = async |owner: &str| server.administer(format!(r#"COMMENT ON ROLE {role} IS '{{"owner":"{owner}"}}'"#)).await;
    server.administer(format!("CREATE ROLE {role}; ALTER DATABASE {} OWNER TO {role}", quoted(&source))).await?;
    owned("origin").await?;
    Box::pin(direct.dump(&source, &mut archive)).await?;
    let copy = format!("{source}_copy");
    owned("another").await?;
    let refused = Box::pin(direct.recover(Cursor::new(archive.clone()), &copy)).await;
    owned("tests").await?;
    let recovered = Box::pin(direct.recover(Cursor::new(archive), &copy)).await;
    for name in [&source, &copy] {
        server.administer(format!("DROP DATABASE IF EXISTS {}", quoted(name))).await?;
    }
    server.administer(format!("DROP ROLE {role}")).await?;
    assert_matches!(refused, Err(PostgresError::Refused { .. }), "a role of another owner");
    recovered.map(drop).map_err(Into::into)
}

#[tokio::test]
async fn a_database_with_pg_cron_waits_for_room_its_other_name_and_one_limit_for_all_sessions() -> Result<(), Box<dyn Error>> {
    let settings = stated(&[("cron.database_name", "shop"), ("shared_preload_libraries", "pg_cron")]);
    let full = settings.clone().into_iter().chain(stated(&[("max_wal_size", "2000TB")])).collect();
    let own = OwnServer::start(image("postgres")?, &full).await?;
    let ([direct, _], server, mut archive) = (own.ports, own.server(), Vec::new());
    let mut administrator = own.login(direct, "postgres", "postgres").await?;
    for statement in ["CREATE DATABASE shop", "CREATE DATABASE contrib_regression"] {
        sqlx::raw_sql(statement).execute(&mut administrator).await?;
    }
    let mut shop = own.login(direct, "postgres", "shop").await?;
    sqlx::raw_sql("CREATE EXTENSION pg_cron; CREATE TABLE note (id int); INSERT INTO note SELECT generate_series(1, 37)").execute(&mut shop).await?;
    Box::pin(server.dump("shop", &mut archive)).await?;
    let recovering = || Box::pin(server.recover(Cursor::new(archive.clone()), "restored"));
    let (before, refused) = (databases(&mut administrator, "").await?, recovering().await);
    assert_matches!(refused, Err(PostgresError::Refused { .. }));
    assert_eq!(databases(&mut administrator, "").await?, before, "names after the refusal");
    sqlx::raw_sql("DROP DATABASE contrib_regression").execute(&mut administrator).await?;
    assert_matches!(recovering().await, Err(PostgresError::Refused { .. }));
    server.reload(&own.configuration(&settings)).await?;
    let restored = recovering().await?;
    assert_eq!((restored.rows, restored.changed), (37, Vec::new()), "rows and differences");
    assert_eq!(databases(&mut administrator, "").await?, ["postgres", "restored", "shop", "template0", "template1"], "names after the recovery");

    let live = server.database_copies(&["shop"]).await?.remove("shop").ok_or("the server has no shop")?;
    let (mut other, mut sessions) = (own.login(direct, "postgres", "shop").await?, Vec::new());
    for session in [&mut shop, &mut other] {
        sessions.push(sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(session).await?);
    }
    let mut signal = async |name: &str| sqlx::raw_sql(AssertSqlSafe(format!("COPY (SELECT) TO PROGRAM 'kill -{name} {}'", sessions.iter().format(" ")))).execute(&mut administrator).await;
    signal("STOP").await?;
    let started = Instant::now();
    let closed = Server { drain: Duration::from_secs(1), ..server }.restore_connections("shop", live.identity, 0).await;
    let waited = started.elapsed();
    signal("CONT").await?;
    assert_matches!(closed, Err(PostgresError::Refused { .. }));
    assert!(waited < Duration::from_secs(5), "{waited:?} for two sessions with a limit of 1 s");
    Ok(())
}

#[rstest]
#[case::a_connection_string("host=nowhere")]
#[case::format_specifiers("5% %I")]
#[tokio::test]
async fn a_name_that_means_something_to_a_tool_comes_back_from_its_archive_whole(#[case] title: &str) -> Result<(), Box<dyn Error>> { comes_back_whole(title).await }
