use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::Arc;

use futures::future::{OptionFuture, join_all};
use itertools::{EitherOrBoth, Itertools};
use rstest::rstest;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgExecutor};
use tempfile::TempDir;
use tokio::time::Instant;
use zirbana_docker::{Docker, Host};
use zirbana_faults::{Failpoint, Fault, sweep, wire};
use zirbana_postgres::backup::{Object, VerifiedRestore};
use zirbana_postgres::docker::{Container, Installed, Instance, Preparation, Restoration, rehearse};
use zirbana_postgres::{PostgresError, Server};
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
    Restore,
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

    const fn direct(&self) -> Instance<'_> { self.server.server("tests", &self.password) }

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

async fn interrupted<T>(
    shared: &SharedServer,
    point: &Arc<Failpoint>,
    user: &str,
    change: impl AsyncFnOnce(Instance<'_>) -> Result<T, PostgresError>,
) -> Result<Option<Result<T, PostgresError>>, Box<dyn Error>> {
    let (password, folder) = (SecretString::from(PASSWORD), TempDir::new_in("/tmp")?);
    let (direct, socket) = (shared.server("tests", &password), folder.path().join("docker.sock"));
    let container = direct.container();
    let engine = container.docker.host().local_socket().ok_or("Docker has no local socket")?;
    let _commands = wire::http(&socket, engine, point, |method, _| !method.is_safe())?;
    let (port, _answers) = wire::postgres(format!("127.0.0.1:{}", shared.port), point).await?;
    let docker = Docker::connect(Host::socket(&socket))?;
    let administrator = zirbana_postgres::Connection { port: NonZero::new(port).ok_or("the wire has no port")?, user, ..direct.administrator };
    let cut = Container { docker: &docker, ..container }.server(Server { administrator, ..*direct });
    let ended = point.run(Box::pin(change(cut))).await;
    let left = format!("NOT EXISTS (SELECT FROM pg_stat_activity WHERE application_name <> '' AND strpos(concat_ws(' ', usename, datname, query), '{user}') > 0)");
    until(&shared.connect("postgres"), left).await?;
    Ok(ended)
}

async fn sides<S>(executor: impl PgExecutor<'_>, restoration: &Restoration<S>) -> Result<Vec<(String, i32, bool, Option<String>)>, sqlx::Error> {
    let held = "SELECT datname::text, datconnlimit, datallowconn, shobj_description(oid, 'pg_database')::jsonb ->> 'owner' FROM pg_database
        WHERE datname = $1 OR strpos(datname, $2) > 0 ORDER BY datconnlimit DESC, datname <> $1";
    sqlx::query_as(held).bind(&restoration.database).bind(restoration.id.simple().to_string()).fetch_all(executor).await
}

async fn databases(executor: impl PgExecutor<'_>, tag: &str) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT datname::text FROM pg_database WHERE strpos(datname, $1) > 0 ORDER BY 1").bind(tag).fetch_all(executor).await
}

fn renamed(before: &BTreeMap<String, String>, names: &[(&str, &str)]) -> BTreeMap<String, String> {
    names.iter().chain(&[("", "")]).filter_map(|&(name, former)| Some((name.to_owned(), before.get(former)?.clone()))).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ARCHIVES]

#[tokio::test]
async fn a_database_whose_name_means_something_to_every_tool_comes_back_from_its_archive_with_its_roles() -> Result<(), Box<dyn Error>> {
    let stock = Stock::new(r#"host=nowhere It's "Näh" \ 5% %I $1"#).await?;
    let before = stock.standing(&stock.tag).await?;
    stock.removed(&stock.tag).await?;
    let verified = match tokio::join!(stock.recover(&stock.source), stock.recover(&stock.source)) {
        (Ok(verified), Err(PostgresError::Refused { .. })) | (Err(PostgresError::Refused { .. }), Ok(verified)) => verified,
        both => return Err(format!("two recoveries at once answered {both:?}").into()),
    };
    assert_eq!((verified.rows, verified.large_objects, verified.changed), (42, 1, Vec::new()), "rows, large objects and differences");
    stock.stands(&stock.tag, &before, "back from the archive").await?;
    let passwords = "SELECT count(rolpassword) FROM pg_authid WHERE strpos(rolname, $1) > 0";
    let passwords = sqlx::query_scalar::<_, i64>(passwords).bind(&stock.tag).fetch_one(&stock.server.connect("postgres")).await?;
    assert_eq!(passwords, 0, "roles that came back with a password");
    Ok(stock.removed(&stock.tag).await?)
}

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
async fn a_recovery_cut_at_any_step_names_no_partial_database_and_its_repeat_starts_over(#[values(Fault::LostReply, Fault::CrashAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let stock = Stock::new("cut").await?;
    let (Stock { server, source, tag, archive, .. }, pool, before) = (&stock, stock.server.connect("postgres"), stock.standing(&stock.tag).await?);
    let swept = sweep(fault, 8, async |point| {
        let target = unique(source);
        server.administer(format!("CREATE ROLE {} SUPERUSER LOGIN PASSWORD '{PASSWORD}'", quoted(&target))).await?;
        let opened = before.clone().into_iter().chain(stock.standing(&target).await?).collect();
        let ended = interrupted(server, point, &target, async |cut| Box::pin(cut.recover(Cursor::new(archive.clone()), &target)).await).await?;
        let is_named = databases(&pool, &target).await?.contains(&target);
        let repeated = stock.recover(&target).await;
        let is_settled = matches!((&ended, is_named, &repeated), (_, true, Err(PostgresError::Refused { .. })) | (Some(Err(_)) | None, false, Ok(_)));
        assert!(is_settled, "{point}: {ended:?}, {target} exists: {is_named}, and its repeat answered {repeated:?}");
        stock.stands(&target, &renamed(&opened, &[(&target, source)]), &format!("after its repeat, {point}")).await?;
        Ok::<_, Box<dyn Error>>(stock.removed(&target).await?)
    });
    swept.await.map_err(|broken| broken.to_string())?;
    stock.stands(tag, &before, "after every cut").await?;
    Ok(stock.removed(tag).await?)
}

#[rstest]
#[case::and_undone(Fault::LostReply)]
#[case::and_repeated(Fault::CrashAfter)]
#[tokio::test]
async fn a_restoration_cut_at_any_step_of_its_exchange_leaves_one_of_both_databases_serving_whole(#[case] fault: Fault) -> Result<(), Box<dyn Error>> {
    let (shared, password, mut archive) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), Vec::new());
    let (direct, pool, source) = (shared.server("tests", &password), shared.connect("postgres"), shared.create_database("origin").await?);
    sqlx::raw_sql("CREATE TABLE note AS SELECT generate_series(1, 37) AS id; CREATE TABLE audit AS SELECT 1 AS id").execute(&shared.connect(&source)).await?;
    Box::pin(direct.dump(&source, &mut archive)).await?;
    let preparation = Preparation { omit: ["public.audit".to_owned()].into(), ..Preparation::default() };
    let swept = sweep(fault, 8, async |point| {
        let serving = shared.create_database("serving").await?;
        let owned = format!("ALTER DATABASE {serving} CONNECTION LIMIT 17; COMMENT ON DATABASE {serving} IS '{{\"owner\": \"tests\"}}'; CREATE ROLE {serving} SUPERUSER LOGIN PASSWORD '{PASSWORD}'");
        shared.administer(owned).await?;
        let (restoration, open) = (Restoration::of(&direct, &serving).await?, (serving.clone(), 17, true, Some("tests".to_owned())));
        let run = async |server: Instance<'_>| Box::pin(restoration.run(&server, Cursor::new(archive.clone()), Some(&preparation))).await;
        let staged = Box::pin(restoration.stage(&direct, Cursor::new(archive.clone()), Some(&preparation))).await?;
        let ended = interrupted(&shared, point, &serving, async |server: Instance<'_>| Box::pin(staged.install(&server)).await).await?;
        match OptionFuture::from((fault == Fault::LostReply).then(|| restoration.undo(&direct))).await {
            Some(Ok(())) => assert_eq!(sides(&pool, &restoration).await?, core::slice::from_ref(&open), "undone after {point}: {ended:?}"),
            Some(Err(PostgresError::Refused { .. })) =>
                assert_eq!(sides(&pool, &restoration).await?.last().map(|(name, ..)| name.clone()), Some(restoration.former_name()), "undo refused after {point}: {ended:?}"),
            Some(Err(other)) => return Err(other.into()),
            None => (),
        }

        let restored = run(direct).await?;
        assert_eq!(run(direct).await?, restored, "answer of a repeat, {point}");
        assert_eq!(sides(&pool, &restoration).await?, [open.clone(), (restoration.former_name(), 0, true, None)], "both databases, {point}");
        let rows = sqlx::query_as::<_, (i64, i64)>("SELECT (SELECT count(*) FROM note), (SELECT count(*) FROM audit)").fetch_one(&shared.connect(&serving)).await?;
        assert_eq!((restored.stage.copy.verified.rows, rows), (38, (37, 0)), "rows of the archive, then those that serve, {point}");
        assert_matches!(restoration.undo(&direct).await, Err(PostgresError::Refused { .. }), "undo of what serves, {point}");
        assert_eq!(restoration.settle(&direct).await?.as_ref(), Some(&restored), "what serves is settled as installed, {point}");
        restored.forget(&direct).await?;
        restored.forget(&direct).await?;
        assert_eq!(sides(&pool, &restoration).await?, [open], "without its former database, {point}");
        shared.administer(format!("DROP DATABASE {serving} WITH (FORCE)")).await?;
        Ok::<_, Box<dyn Error>>(shared.administer(format!("DROP ROLE {serving}")).await?)
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(shared.administer(format!("DROP DATABASE {source} WITH (FORCE)")).await?)
}

#[tokio::test]
async fn a_copy_has_the_contents_of_its_source_and_a_changed_character_is_found() -> Result<(), Box<dyn Error>> {
    const CONTENTS: &str = "CREATE TABLE visit (id int, at timestamptz DEFAULT '2031-05-06 07:08+02', took interval DEFAULT '1 day 2 hours', paid money DEFAULT 12.5, shown bytea DEFAULT '\\x00ff');
        CREATE TABLE booking (note text, length int GENERATED ALWAYS AS (length(note)) STORED) INHERITS (visit);
        ALTER TABLE visit ADD COLUMN guests int DEFAULT 2;
        INSERT INTO booking (id, note) SELECT id, 'guest ' || id FROM generate_series(1, 40) id;
        SELECT lo_create(4242), lo_put(4242, 3000000, 'end');";
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let (direct, source, mut archive) = (shared.server("tests", &password), shared.create_database("compared").await?, Vec::new());
    sqlx::raw_sql(CONTENTS).execute(&shared.connect(&source)).await?;
    Box::pin(direct.dump(&source, &mut archive)).await?;
    let target = format!("{source}_copy");
    let restored = Box::pin(direct.recover(Cursor::new(archive), &target)).await?;
    assert_eq!((restored.rows, restored.changed), (40, Vec::new()), "rows of a copy whose inherited columns stand in another order");

    shared.administer(format!("ALTER DATABASE {target} SET timezone = 'Asia/Tehran'; ALTER DATABASE {target} SET bytea_output = 'escape'")).await?;
    sqlx::raw_sql("UPDATE booking SET note = 'guesT 7' WHERE id = 7; SELECT lo_put(4242, 1500000, 'x')").execute(&shared.connect(&target)).await?;
    let (captured, changed) = (direct.inventory(&source).await?, direct.inventory(&target).await?);
    let refused = match captured.verify(&changed) {
        Err(PostgresError::Restore(lost)) => Ok(lost.into_iter().map(|difference| difference.object).collect::<Vec<_>>()),
        other => Err(format!("a changed copy counts as its source: {other:?}")),
    };
    assert_eq!(refused?, [Object::LargeObjects, Object::Contents("public.booking".to_owned())], "what the comparison names");
    shared.administer(format!("DROP DATABASE {target} WITH (FORCE)")).await?;
    Ok(shared.administer(format!("DROP DATABASE {source} WITH (FORCE)")).await?)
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
    let container = direct.container();
    let rehearsed = Box::pin(rehearse(container.docker, &container.project.namespace, &snapshot.image, Cursor::new(archive))).await;
    for removal in [format!("DROP DATABASE {source}"), format!("DROP ROLE {role}"), format!("DROP TABLESPACE {role}")] {
        sqlx::raw_sql(AssertSqlSafe(removal)).execute(&mut administrator).await?;
    }
    assert_eq!(rehearsed?.changed, []);
    Ok(())
}

#[tokio::test]
async fn nothing_reaches_a_cluster_that_is_not_the_recorded_one() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let (direct, live) = (shared.server("tests", &password), shared.create_database("serving").await?);
    let restoration = Restoration::of(&direct, &live).await?;
    let (actual, recorded) = (restoration.system, restoration.system ^ 1);
    let server = direct.container().server(Server { system: Some(recorded), ..*direct });
    let misplaced = async |connection: &mut PgConnection| Ok(sqlx::raw_sql("CREATE TABLE misplaced (id int)").execute(connection).await.map(drop)?);
    let outcomes = [
        server.with_cluster(&live, Some(actual), misplaced).await,
        server.rebuild_indexes(&live, &[]).await,
        Restoration::of(&server, &live).await.map(drop),
        restoration.admit(&server).await,
        Restoration { system: recorded, ..restoration }.undo(&direct).await,
    ];
    let untouched = sqlx::query_scalar::<_, bool>("SELECT to_regclass('misplaced') IS NULL").fetch_one(&shared.connect(&live)).await?;
    shared.administer(format!("DROP DATABASE {live} WITH (FORCE)")).await?;
    assert!(untouched);
    for outcome in outcomes {
        assert_matches!(outcome, Err(PostgresError::ClusterMismatch { expected, found }) if (expected, found) == (recorded, actual));
    }
    Ok(())
}

#[tokio::test]
async fn former_databases_of_two_restorations_are_forgotten_latest_first_and_again() -> Result<(), Box<dyn Error>> {
    let (server, password, mut archive) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), Vec::new());
    let (direct, serving) = (server.server("tests", &password), server.create_database("serving").await?);
    Box::pin(direct.dump(&serving, &mut archive)).await?;
    let mut restorations = Vec::<Restoration<Installed>>::new();
    for _ in 0..2 {
        let restoration = Restoration::of(&direct, &serving).await?;
        restorations.push(Box::pin(restoration.run(&direct, Cursor::new(archive.clone()), None)).await?);
    }
    for restoration in restorations.iter().rev().chain(&restorations) {
        restoration.forget(&direct).await?;
        assert_eq!(sides(&server.connect("postgres"), restoration).await?.len(), 1, "databases of {restoration:?}");
    }
    Ok(server.administer(format!("DROP DATABASE {serving} WITH (FORCE)")).await?)
}

#[tokio::test]
async fn what_somebody_does_to_the_databases_of_a_restoration_costs_its_report_and_no_data() -> Result<(), Box<dyn Error>> {
    let (server, password, mut archive) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), Vec::new());
    let (direct, serving) = (server.server("tests", &password), server.create_database("serving").await?);
    sqlx::raw_sql("CREATE TABLE note AS SELECT generate_series(1, 37) AS id").execute(&server.connect(&serving)).await?;
    Box::pin(direct.dump(&serving, &mut archive)).await?;
    let planned = Restoration::of(&direct, &serving).await?;
    let copy = quoted(&planned.copy_name());
    for change in [format!("COMMENT ON DATABASE {copy} IS 'mine'"), format!("ALTER DATABASE {copy} CONNECTION LIMIT 3")] {
        Box::pin(planned.stage(&direct, Cursor::new(archive.clone()), None)).await?;
        server.administer(change.clone()).await?;
        assert_matches!(planned.staged(&direct).await, Err(PostgresError::Refused { .. }), "a staged copy after {change}");
    }

    let staged = Box::pin(planned.stage(&direct, Cursor::new(archive.clone()), None)).await?;
    staged.close(&direct).await?;
    assert_matches!(Restoration::of(&direct, &serving).await, Err(PostgresError::Refused { .. }), "a second restoration of a closed database");
    let saved = serde_json::to_vec(&planned)?;
    let installed = serde_path_to_error::deserialize::<_, Restoration>(&mut serde_json::Deserializer::from_slice(&saved))?.staged(&direct).await?.install(&direct).await?;
    assert_matches!(staged.reopen(&direct).await, Err(PostgresError::Refused { .. }), "return to former data that no longer serves");
    server.administer(format!("COMMENT ON DATABASE {} IS 'mine'", quoted(&planned.former_name()))).await?;
    installed.reopen(&direct).await?;
    let rows = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note").fetch_one(&server.connect(&planned.former_name())).await?;
    assert_eq!(rows, 37, "rows its administrator reads in the former database");
    installed.forget(&direct).await?;
    assert_eq!(sides(&server.connect("postgres"), &planned).await?, [(serving.clone(), -1, true, None)], "databases at the end");

    let staged = Box::pin(Restoration::of(&direct, &serving).await?.stage(&direct, Cursor::new(archive), None)).await?;
    server.administer(format!("DROP DATABASE {serving} WITH (FORCE)")).await?;
    assert_matches!(staged.install(&direct).await, Err(PostgresError::Refused { .. }), "a database that was dropped meanwhile");
    staged.undo(&direct).await?;
    assert_eq!(sides(&server.connect("postgres"), &staged).await?, [], "the copy of a database that was dropped");
    Ok(())
}

#[tokio::test]
async fn a_refused_change_leaves_every_name_and_what_it_holds() -> Result<(), Box<dyn Error>> {
    const OBSTACLES: [(&str, [&str; 2], Change); 5] = [
        ("a name that exists", [""; 2], Change::Recover { length: 0 }),
        ("a name one byte too long", [""; 2], Change::Recover { length: 53 }),
        ("a role another owner manages", [r#"COMMENT ON ROLE "<name> owner" IS 'another'"#, r#"COMMENT ON ROLE "<name> owner" IS 'half: 50%'"#], Change::Recover { length: 30 }),
        ("a slot", ["SELECT pg_create_logical_replication_slot('kept_<tag>', 'pgoutput')", "SELECT pg_drop_replication_slot('kept_<tag>')"], Change::Restore),
        (
            "a subscription",
            ["CREATE SUBSCRIPTION follower CONNECTION 'host=publisher.invalid' PUBLICATION orders WITH (connect = false, slot_name = NONE)", "DROP SUBSCRIPTION follower"],
            Change::Restore,
        ),
    ];
    let stock = Stock::new("kept").await?;
    let Stock { server, source, tag, .. } = &stock;
    let mut session = PgConnection::connect_with(&server.login(source).options([("event_triggers", "off")])).await?;
    for (obstacle, statements, change) in OBSTACLES {
        let [arise, clear] = statements.map(|statement| statement.replace("<name>", source).replace("<tag>", tag.trim_start_matches('-')));
        sqlx::raw_sql(AssertSqlSafe(arise)).execute(&mut session).await?;
        let before = stock.standing(tag).await?;
        let answer = match change {
            Change::Recover { length } => stock.recover(&format!("{source:_<length$}")).await.map(drop),
            Change::Restore => Restoration::of(&stock.direct(), source).await?.admit(&stock.direct()).await,
        };
        assert_matches!(answer, Err(PostgresError::Refused { .. }), "{obstacle}");
        stock.stands(tag, &before, obstacle).await?;
        sqlx::raw_sql(AssertSqlSafe(clear)).execute(&mut session).await?;
    }
    let truncated = Box::pin(stock.direct().recover(Cursor::new(vec![0; 700]), &format!("{source} other"))).await;
    assert_matches!(truncated, Err(PostgresError::Refused { .. }), "bytes that are no archive");
    session.close().await?;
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
    let own = OwnServer::start(image("postgres")?, &settings).await?;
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
    assert_matches!(refused, Err(PostgresError::Refused { .. }), "its other name is taken");
    assert_eq!(databases(&mut administrator, "").await?, before, "names after the refusal");
    sqlx::raw_sql("DROP DATABASE contrib_regression").execute(&mut administrator).await?;
    server.reload(&own.configuration(&full)).await?;
    assert_matches!(recovering().await, Err(PostgresError::Refused { .. }), "WAL has no room beside a copy");
    assert_matches!(Box::pin(server.dump("shop", &mut Vec::new())).await, Err(PostgresError::Refused { .. }), "WAL has no room beside an archive");
    server.reload(&own.configuration(&settings)).await?;
    let restored = recovering().await?;
    assert_eq!((restored.rows, restored.changed), (37, Vec::new()), "rows and differences");
    assert_eq!(databases(&mut administrator, "").await?, ["postgres", "restored", "shop", "template0", "template1"], "names after the recovery");

    let restoration = Box::pin(Restoration::of(&server, "shop").await?.stage(&server, Cursor::new(archive.clone()), None)).await?;
    let (mut other, mut sessions) = (own.login(direct, "postgres", "shop").await?, Vec::new());
    for session in [&mut shop, &mut other] {
        sessions.push(sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(session).await?);
    }
    let mut signal = async |name: &str| sqlx::raw_sql(AssertSqlSafe(format!("COPY (SELECT) TO PROGRAM 'kill -{name} {}'", sessions.iter().format(" ")))).execute(&mut administrator).await;
    signal("STOP").await?;
    let started = Instant::now();
    let closed = restoration.close(&server.container().server(Server { drain: Duration::from_secs(1), ..*server })).await;
    let waited = started.elapsed();
    signal("CONT").await?;
    assert_matches!(closed, Err(PostgresError::Refused { .. }));
    assert!(waited < Duration::from_secs(5), "{waited:?} for two sessions with a limit of 1 s");
    let [open, copy] = [("shop", -1), (&restoration.copy_name(), 0)].map(|(name, limit)| (name.to_owned(), limit, true, None));
    let closed = ("shop".to_owned(), 0, true, None);
    assert_eq!(sides(&mut administrator, &restoration).await?, [copy.clone(), open.clone()], "a database that could not be closed is open again");
    restoration.close(&server).await?;
    assert_eq!(sides(&mut administrator, &restoration).await?.into_iter().find(|(name, ..)| name == "shop"), Some(closed), "a closed database");
    restoration.reopen(&server).await?;
    assert_eq!(sides(&mut administrator, &restoration).await?, [copy, open.clone()], "a database reopened beside its copy");
    restoration.undo(&server).await?;
    assert_eq!(sides(&mut administrator, &restoration).await?, [open], "the database without its copy");
    Ok(())
}
