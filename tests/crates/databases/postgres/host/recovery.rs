use core::{assert_matches, error::Error, slice, time::Duration};
use std::collections::BTreeSet;
use std::io::Cursor;
use std::sync::Arc;

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use rstest::rstest;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgExecutor};
use tokio::time::Instant;
use zirbana_faults::{Failpoint, Fault, sweep};
use zirbana_postgres::backup::{Object, VerifiedRestore};
use zirbana_postgres::docker::{Instance, Preparation, Restoration, rehearse};
use zirbana_postgres::{PostgresError, Server};
use zirbana_postgres_tests::{OwnServer, PASSWORD, SharedServer, image, unique, until};

use super::interrupted;
use crate::fixtures::stated;

// --- [TYPES] ---------------------------------------------------------------------------

struct Stock {
    server: SharedServer,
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
        let archive = archived(&server.server("tests"), &source).await?;
        Ok(Self { server, source, tag, archive })
    }

    const fn direct(&self) -> Instance<'_> { self.server.server("tests") }

    async fn recover(&self, target: &str) -> Result<VerifiedRestore, PostgresError> { Box::pin(self.direct().recover(Cursor::new(self.archive.clone()), target)).await }

    async fn holdings(&self, tag: &str) -> Result<BTreeSet<(String, String)>, Box<dyn Error>> {
        const HELD: &str = r#"pg_dump --create --restrict-key=tests && psql -XqAt --command="$0""#;
        const STATISTICS: &str = "SELECT concat_ws(' ', tablename, attname, null_frac, avg_width, n_distinct, most_common_vals::text, histogram_bounds::text, correlation)
            FROM pg_stats WHERE schemaname = 'Näh 5%'";
        let roles = self.server.output("postgres", &["pg_dumpall", "--roles-only", "--no-role-passwords"]).await?;
        let names = databases(&self.server.connect("postgres"), tag).await?;
        let held = names.into_iter().map(async |name| {
            let text = self.server.output(&name, &["sh", "-c", HELD, STATISTICS]).await?.replace(&name, &self.source);
            Ok::<_, Box<dyn Error>>(text.lines().map(|line| (name.clone(), line.to_owned())).collect::<Vec<_>>())
        });
        let held = join_all(held).await.into_iter().collect::<Result<Vec<_>, _>>()?.concat();
        Ok(roles.lines().filter(|line| line.contains(tag)).map(|line| (String::new(), line.to_owned())).chain(held).collect())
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

async fn archived(server: &Instance<'_>, database: &str) -> Result<Vec<u8>, PostgresError> {
    let mut archive = Vec::new();
    Box::pin(server.dump(database, &mut archive)).await.map(|_| archive)
}

async fn interrupted_as<T>(
    shared: &SharedServer,
    point: &Arc<Failpoint>,
    user: &str,
    change: impl AsyncFnOnce(Instance<'_>) -> Result<T, PostgresError>,
) -> Result<Option<Result<T, PostgresError>>, Box<dyn Error>> {
    let direct = shared.server("tests");
    let own = direct.container().server(Server { administrator: zirbana_postgres::Connection { user, ..direct.administrator }, ..*direct });
    let ended = interrupted(&own, point, change).await?;
    let left = format!("NOT EXISTS (SELECT FROM pg_stat_activity WHERE application_name <> '' AND strpos(concat_ws(' ', usename, datname, query), '{user}') > 0)");
    until(&shared.connect("postgres"), left).await?;
    Ok(ended)
}

async fn sides<S>(executor: impl PgExecutor<'_>, restoration: &Restoration<S>) -> Result<Vec<(String, i32, Option<String>)>, sqlx::Error> {
    let held = "SELECT datname::text, datconnlimit, shobj_description(oid, 'pg_database')::jsonb ->> 'owner' FROM pg_database
        WHERE datname = $1 OR strpos(datname, $2) > 0 ORDER BY datconnlimit DESC, datname <> $1";
    sqlx::query_as(held).bind(&restoration.database).bind(restoration.id.simple().to_string()).fetch_all(executor).await
}

async fn databases(executor: impl PgExecutor<'_>, tag: &str) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT datname::text FROM pg_database WHERE strpos(datname, $1) > 0 ORDER BY 1").bind(tag).fetch_all(executor).await
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ARCHIVES]

#[tokio::test]
async fn a_database_whose_name_means_something_to_every_tool_comes_back_from_its_archive_with_its_roles() -> Result<(), Box<dyn Error>> {
    let stock = Stock::new(r#"host=nowhere It's "Näh" \ 5% %I $1"#).await?;
    let before = stock.holdings(&stock.tag).await?;
    stock.removed(&stock.tag).await?;
    let verified = match tokio::join!(stock.recover(&stock.source), stock.recover(&stock.source)) {
        (Ok(verified), Err(PostgresError::Refused { .. })) | (Err(PostgresError::Refused { .. }), Ok(verified)) => verified,
        both => return Err(format!("two recoveries at once answered {both:?}").into()),
    };
    assert_eq!((verified.rows, verified.large_objects, verified.changed), (42, 1, Vec::new()), "rows, large objects and differences");
    assert_eq!(&stock.holdings(&stock.tag).await? ^ &before, BTreeSet::new(), "lines of a dump before the loss or after the recovery alone");
    let passwords = "SELECT count(rolpassword) FROM pg_authid WHERE strpos(rolname, $1) > 0";
    let passwords = sqlx::query_scalar::<_, i64>(passwords).bind(&stock.tag).fetch_one(&stock.server.connect("postgres")).await?;
    assert_eq!(passwords, 0, "roles that came back with a password");
    Ok(stock.removed(&stock.tag).await?)
}

#[tokio::test]
async fn a_copy_of_a_busy_database_has_its_contents_and_a_changed_character_is_found() -> Result<(), Box<dyn Error>> {
    const CONTENTS: &str = "CREATE TABLE visit (id int, at timestamptz DEFAULT '2031-05-06 07:08+02', took interval DEFAULT '1 day 2 hours', paid money DEFAULT 12.5, shown bytea DEFAULT '\\x00ff');
        CREATE TABLE booking (note text, length int GENERATED ALWAYS AS (length(note)) STORED) INHERITS (visit);
        ALTER TABLE visit ADD COLUMN guests int DEFAULT 2;
        INSERT INTO booking (id, note) SELECT id, 'guest ' || id FROM generate_series(1, 40) id;
        SELECT lo_create(4242), lo_put(4242, 3000000, 'end');
        CREATE SEQUENCE ticket;";
    let shared = SharedServer::of_this_run()?;
    let (direct, source, mut archive) = (shared.server("tests"), shared.database("busy").await?, Vec::new());
    source.execute(CONTENTS).await?;
    let drawing = async {
        loop {
            if let Err(stopped) = source.execute("SELECT count(nextval('ticket')) FROM generate_series(1, 1000)").await {
                break stopped;
            }
        }
    };
    tokio::select! {
        stopped = drawing => return Err(stopped.into()),
        captured = Box::pin(direct.dump(&source.name, &mut archive)) => drop(captured?),
    }
    let target = format!("{}_copy", source.name);
    let restored = Box::pin(direct.recover(Cursor::new(archive), &target)).await?;
    assert_eq!((restored.rows, restored.changed), (40, Vec::new()), "rows of a copy whose inherited columns stand in another order");

    shared.administer(format!("ALTER DATABASE {target} SET timezone = 'Asia/Tehran'; ALTER DATABASE {target} SET bytea_output = 'escape'")).await?;
    let changes = "UPDATE booking SET note = 'guesT 7' WHERE id = 7; SELECT lo_put(4242, 1500000, 'x'); ALTER SEQUENCE ticket RESTART 1000000000";
    sqlx::raw_sql(changes).execute(&shared.connect(&target)).await?;
    let compared = direct.inventory(&source.name).await?.verify(&direct.inventory(&target).await?);
    let expected = [Object::LargeObjects, Object::Contents("public.booking".to_owned())];
    assert_matches!(compared, Err(PostgresError::Restore(lost)) if lost.iter().map(|difference| &difference.object).eq(&expected));
    Ok(())
}

#[tokio::test]
async fn a_role_that_sorts_in_a_tablespace_comes_back_where_that_tablespace_is_missing() -> Result<(), Box<dyn Error>> {
    let (shared, role) = (SharedServer::of_this_run()?, quoted(&unique("sorter")));
    let (direct, source, mut archive) = (shared.server("tests"), shared.database("sorted").await?, Vec::new());
    let mut administrator = PgConnection::connect_with(&shared.login("postgres")).await?;
    let settings = format!("CREATE ROLE {role}; ALTER ROLE {role} SET temp_tablespaces = {role}; ALTER ROLE {role} IN DATABASE {} SET temp_tablespaces = {role}", source.name);
    for statement in ["SET allow_in_place_tablespaces = on", &format!("CREATE TABLESPACE {role} LOCATION ''"), &settings] {
        sqlx::raw_sql(AssertSqlSafe(statement.to_owned())).execute(&mut administrator).await?;
    }
    let snapshot = Box::pin(direct.dump(&source.name, &mut archive)).await?;
    let container = direct.container();
    let rehearsed = Box::pin(rehearse(container.docker, &snapshot.image, Cursor::new(archive))).await;
    drop(source);
    shared.administer(format!("DROP ROLE {role}")).await?;
    shared.administer(format!("DROP TABLESPACE {role}")).await?;
    assert_eq!(rehearsed?.changed, []);
    Ok(())
}

#[tokio::test]
async fn an_archive_of_another_owner_comes_back_with_the_roles_its_server_has() -> Result<(), Box<dyn Error>> {
    let (shared, role) = (SharedServer::of_this_run()?, unique("writer"));
    let (direct, source) = (shared.server("tests"), shared.database("origin").await?);
    let owned = |owner: &str| shared.administer(format!(r#"COMMENT ON ROLE {} IS '{{"owner":"{owner}"}}'"#, quoted(&role)));
    shared.administer(format!("CREATE ROLE {0}; ALTER DATABASE {1} OWNER TO {0}", quoted(&role), source.name)).await?;
    owned("origin").await?;
    let archive = archived(&direct, &source.name).await?;
    owned("tests").await?;
    let recovered = Box::pin(direct.recover(Cursor::new(archive), &format!("{}_copy", source.name))).await;
    drop(source);
    shared.administer(format!("DROP ROLE {}", quoted(&role))).await?;
    Ok(recovered.map(drop)?)
}

// --- [INTERRUPTIONS]

#[rstest]
#[tokio::test]
async fn a_recovery_cut_at_any_step_names_no_partial_database_and_its_repeat_starts_over(#[values(Fault::LostReply, Fault::CrashAfter)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let stock = Stock::new("cut").await?;
    let (Stock { server, source, tag, archive }, pool, before) = (&stock, stock.server.connect("postgres"), stock.holdings(&stock.tag).await?);
    let swept = sweep(fault, 8, async |point| {
        let target = unique(source);
        server.administer(format!("CREATE ROLE {} SUPERUSER LOGIN PASSWORD '{PASSWORD}'", quoted(&target))).await?;
        let copied = before.iter().filter(|(name, _)| name == source).map(|(_, line)| (target.clone(), line.clone()));
        let expected = copied.chain(stock.holdings(&target).await?).collect::<BTreeSet<_>>();
        let ended = interrupted_as(server, point, &target, async |cut| Box::pin(cut.recover(Cursor::new(archive.clone()), &target)).await).await?;
        let is_named = databases(&pool, &target).await?.contains(&target);
        assert_matches!(
            (&ended, is_named, stock.recover(&target).await),
            (_, true, Err(PostgresError::Refused { .. })) | (Some(Err(_)) | None, false, Ok(_)),
            "{point}: how it ended, whether {target} exists, and what its repeat answered"
        );
        assert_eq!(&stock.holdings(&target).await? ^ &expected, BTreeSet::new(), "after its repeat, {point}");
        Ok::<_, Box<dyn Error>>(stock.removed(&target).await?)
    });
    swept.await.map_err(|broken| broken.to_string())?;
    assert_eq!(&stock.holdings(tag).await? ^ &before, BTreeSet::new(), "after every cut");
    Ok(stock.removed(tag).await?)
}

#[rstest]
#[case::and_undone(Fault::LostReply)]
#[case::and_repeated(Fault::CrashAfter)]
#[tokio::test]
async fn a_restoration_cut_at_any_step_of_its_exchange_leaves_one_of_both_databases_serving_whole(#[case] fault: Fault) -> Result<(), Box<dyn Error>> {
    let shared = SharedServer::of_this_run()?;
    let (direct, pool, source) = (shared.server("tests"), shared.connect("postgres"), shared.database("origin").await?);
    source.execute("CREATE TABLE note AS SELECT generate_series(1, 37) AS id; CREATE TABLE audit AS SELECT 1 AS id").await?;
    let archive = archived(&direct, &source.name).await?;
    let preparation = Preparation { omit: ["public.audit".to_owned()].into(), ..Preparation::default() };
    let swept = sweep(fault, 8, async |point| {
        let database = shared.database("serving").await?;
        let serving = &database.name;
        let owned = format!("ALTER DATABASE {serving} CONNECTION LIMIT 17; COMMENT ON DATABASE {serving} IS '{{\"owner\": \"tests\"}}'; CREATE ROLE {serving} SUPERUSER LOGIN PASSWORD '{PASSWORD}'");
        shared.administer(owned).await?;
        let (restoration, open) = (Restoration::of(&direct, serving).await?, (serving.clone(), 17, Some("tests".to_owned())));
        let staged = Box::pin(restoration.stage(&direct, Cursor::new(archive.clone()), Some(&preparation))).await?;
        let ended = interrupted_as(&shared, point, serving, async |server: Instance<'_>| Box::pin(staged.install(&server)).await).await?;
        match OptionFuture::from((fault == Fault::LostReply).then(|| restoration.undo(&direct))).await {
            Some(Ok(())) => assert_eq!(sides(&pool, &restoration).await?, slice::from_ref(&open), "undone after {point}: {ended:?}"),
            Some(Err(PostgresError::Refused { .. })) => {
                let sides = sides(&pool, &restoration).await?;
                assert_eq!(sides.last().map(|(name, ..)| name), Some(&restoration.former_name()), "undo refused after {point}: {ended:?}");
            }
            Some(Err(other)) => return Err(other.into()),
            None => (),
        }

        let run = async || Box::pin(restoration.run(&direct, Cursor::new(archive.clone()), Some(&preparation))).await;
        let restored = run().await?;
        assert_eq!(run().await?, restored, "answer of a repeat, {point}");
        assert_eq!(sides(&pool, &restoration).await?, [open.clone(), (restoration.former_name(), 0, None)], "both databases, {point}");
        let rows = database.value::<Vec<i64>>("SELECT ARRAY[(SELECT count(*) FROM note), (SELECT count(*) FROM audit)]").await?;
        assert_eq!((restored.stage.copy.verified.rows, rows), (38, vec![37, 0]), "rows of the archive, then those that serve, {point}");
        assert_matches!(restoration.undo(&direct).await, Err(PostgresError::Refused { .. }), "undo of what serves, {point}");
        assert_eq!(restoration.settle(&direct).await?.as_ref(), Some(&restored), "what serves is settled as installed, {point}");
        restored.forget(&direct).await?;
        assert_eq!(sides(&pool, &restoration).await?, [open], "without its former database, {point}");
        Ok::<_, Box<dyn Error>>(shared.administer(format!("DROP ROLE {serving}")).await?)
    });
    Ok(swept.await.map(drop).map_err(|broken| broken.to_string())?)
}

// --- [REFUSALS]

#[tokio::test]
async fn nothing_reaches_a_cluster_that_is_not_the_recorded_one() -> Result<(), Box<dyn Error>> {
    let shared = SharedServer::of_this_run()?;
    let (direct, live) = (shared.server("tests"), shared.database("serving").await?);
    let restoration = Restoration::of(&direct, &live.name).await?;
    let (actual, recorded) = (restoration.system, restoration.system ^ 1);
    let server = direct.container().server(Server { system: Some(recorded), ..*direct });
    let misplaced = async |connection: &mut PgConnection| Ok(sqlx::raw_sql("CREATE TABLE misplaced (id int)").execute(connection).await.map(drop)?);
    let outcomes = [
        server.with_cluster(&live.name, misplaced).await,
        server.rebuild_indexes(&live.name, &[]).await,
        Restoration::of(&server, &live.name).await.map(drop),
        restoration.admit(&server).await,
        Restoration { system: recorded, ..restoration }.undo(&direct).await,
    ];
    for outcome in outcomes {
        assert_matches!(outcome, Err(PostgresError::ClusterMismatch { expected, found }) if (expected, found) == (recorded, actual));
    }
    assert!(live.value::<bool>("SELECT to_regclass('misplaced') IS NULL").await?, "a table made on another cluster");
    Ok(())
}

#[tokio::test]
async fn a_refused_change_leaves_every_name_and_what_it_holds() -> Result<(), Box<dyn Error>> {
    const SLOT: &str = "SELECT pg_create_logical_replication_slot('kept', 'pgoutput')";
    const SUBSCRIPTION: &str = "CREATE SUBSCRIPTION follower CONNECTION 'host=publisher.invalid' PUBLICATION orders WITH (connect = false, slot_name = NONE)";
    let stock = Stock::new("kept").await?;
    let Stock { server, source, tag, .. } = &stock;
    let owned = |owner: &str| format!("COMMENT ON ROLE {} IS '{owner}'", quoted(&format!("{source} owner")));
    let mut session = PgConnection::connect_with(&server.login(source).options([("event_triggers", "off")])).await?;
    let obstacles = [
        ("a name that exists", String::new(), String::new(), Some(source.clone())),
        ("a name one byte too long", String::new(), String::new(), Some(format!("{source:_<53}"))),
        ("a role another owner manages", owned("another"), owned("half: 50%"), Some(format!("{source:_<30}"))),
        ("a slot", SLOT.to_owned(), "SELECT pg_drop_replication_slot('kept')".to_owned(), None),
        ("a subscription", SUBSCRIPTION.to_owned(), "DROP SUBSCRIPTION follower".to_owned(), None),
    ];
    for (obstacle, arise, clear, target) in obstacles {
        sqlx::raw_sql(AssertSqlSafe(arise)).execute(&mut session).await?;
        let before = stock.holdings(tag).await?;
        let answer = match target {
            Some(target) => stock.recover(&target).await.map(drop),
            None => Restoration::of(&stock.direct(), source).await?.admit(&stock.direct()).await,
        };
        assert_matches!(answer, Err(PostgresError::Refused { .. }), "{obstacle}");
        assert_eq!(&stock.holdings(tag).await? ^ &before, BTreeSet::new(), "{obstacle}");
        sqlx::raw_sql(AssertSqlSafe(clear)).execute(&mut session).await?;
    }
    let truncated = Box::pin(stock.direct().recover(Cursor::new(vec![0; 700]), &format!("{source} other"))).await;
    assert_matches!(truncated, Err(PostgresError::Refused { .. }), "bytes that are no archive");
    session.close().await?;
    Ok(stock.removed(tag).await?)
}

#[tokio::test]
async fn what_somebody_does_to_the_databases_of_a_restoration_costs_its_report_and_no_data() -> Result<(), Box<dyn Error>> {
    let shared = SharedServer::of_this_run()?;
    let (direct, database, pool) = (shared.server("tests"), shared.database("serving").await?, shared.connect("postgres"));
    let serving = database.name.as_str();
    database.execute("CREATE TABLE note AS SELECT generate_series(1, 37) AS id").await?;
    let archive = archived(&direct, serving).await?;
    let copy = || Cursor::new(archive.clone());
    let restoring = async || Box::pin(Restoration::of(&direct, serving).await?.run(&direct, copy(), None)).await;
    let restorations = [restoring().await?, restoring().await?];
    for restoration in restorations.iter().rev().chain(&restorations) {
        restoration.forget(&direct).await?;
        assert_eq!(sides(&pool, restoration).await?.len(), 1, "former databases are forgotten latest first, and again");
    }

    let planned = Restoration::of(&direct, serving).await?;
    let copied = quoted(&planned.copy_name());
    for change in [format!("COMMENT ON DATABASE {copied} IS 'mine'"), format!("ALTER DATABASE {copied} CONNECTION LIMIT 3")] {
        Box::pin(planned.stage(&direct, copy(), None)).await?;
        shared.administer(change.clone()).await?;
        assert_matches!(planned.staged(&direct).await, Err(PostgresError::Refused { .. }), "a staged copy after {change}");
    }
    let staged = Box::pin(planned.stage(&direct, copy(), None)).await?;
    staged.close(&direct).await?;
    assert_matches!(Restoration::of(&direct, serving).await, Err(PostgresError::Refused { .. }), "a second restoration of a closed database");
    let installed = planned.staged(&direct).await?.install(&direct).await?;
    assert_matches!(staged.reopen(&direct).await, Err(PostgresError::Refused { .. }), "return to former data that no longer serves");
    shared.administer(format!("COMMENT ON DATABASE {} IS 'mine'", quoted(&planned.former_name()))).await?;
    installed.reopen(&direct).await?;
    let rows = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note").fetch_one(&shared.connect(&planned.former_name())).await?;
    assert_eq!(rows, 37, "rows its administrator reads in the former database");
    installed.forget(&direct).await?;
    assert_eq!(sides(&pool, &planned).await?, [(serving.to_owned(), -1, None)], "databases at the end");

    let staged = Box::pin(Restoration::of(&direct, serving).await?.stage(&direct, copy(), None)).await?;
    shared.administer(format!("DROP DATABASE {serving} WITH (FORCE)")).await?;
    assert_matches!(staged.install(&direct).await, Err(PostgresError::Refused { .. }), "a database that was dropped meanwhile");
    staged.undo(&direct).await?;
    assert_eq!(sides(&pool, &staged).await?, [], "the copy of a database that was dropped");
    Ok(())
}

#[tokio::test]
async fn a_database_with_pg_cron_waits_for_room_its_other_name_and_one_limit_for_all_sessions() -> Result<(), Box<dyn Error>> {
    let settings = stated(&[("cron.database_name", "shop"), ("shared_preload_libraries", "pg_cron")]);
    let full = stated(&[("cron.database_name", "shop"), ("max_wal_size", "2000TB"), ("shared_preload_libraries", "pg_cron")]);
    let own = OwnServer::start(image("postgres")?, &settings).await?;
    let server = own.server();
    own.execute("postgres", &["CREATE DATABASE shop", "CREATE DATABASE contrib_regression"]).await?;
    own.execute("shop", &["CREATE EXTENSION pg_cron; CREATE TABLE note (id int); INSERT INTO note SELECT generate_series(1, 37)"]).await?;
    let archive = archived(&server, "shop").await?;
    let recovering = || Box::pin(server.recover(Cursor::new(archive.clone()), "restored"));
    let mut administrator = own.login(own.ports[0], "postgres", "postgres").await?;
    let before = databases(&mut administrator, "").await?;
    assert_matches!(recovering().await, Err(PostgresError::Refused { .. }), "its other name is taken");
    assert_eq!(databases(&mut administrator, "").await?, before, "names after the refusal");
    own.execute("postgres", &["DROP DATABASE contrib_regression"]).await?;
    server.reload(&own.configured(&full)).await?;
    assert_matches!(recovering().await, Err(PostgresError::Refused { .. }), "WAL has no room beside a copy");
    assert_matches!(Box::pin(server.dump("shop", &mut Vec::new())).await, Err(PostgresError::Refused { .. }), "WAL has no room beside an archive");
    server.reload(&own.configured(&settings)).await?;
    let restored = recovering().await?;
    assert_eq!((restored.rows, restored.changed), (37, Vec::new()), "rows and differences");
    assert_eq!(databases(&mut administrator, "").await?, ["postgres", "restored", "shop", "template0", "template1"], "names after the recovery");

    let restoration = Box::pin(Restoration::of(&server, "shop").await?.stage(&server, Cursor::new(archive.clone()), None)).await?;
    let (mut shop, mut other, mut sessions) = (own.login(own.ports[0], "postgres", "shop").await?, own.login(own.ports[0], "postgres", "shop").await?, Vec::new());
    for session in [&mut shop, &mut other] {
        sessions.push(sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(session).await?);
    }
    let mut signal = async |name: &str| sqlx::raw_sql(AssertSqlSafe(format!("COPY (SELECT) TO PROGRAM 'kill -{name} {}'", sessions.iter().format(" ")))).execute(&mut administrator).await;
    signal("STOP").await?;
    let started = Instant::now();
    let closed = restoration.close(&server.container().server(Server { drain: Duration::from_secs(1), ..*server })).await;
    let waited = started.elapsed();
    signal("CONT").await?;
    assert_matches!((closed, waited.as_secs()), (Err(PostgresError::Refused { .. }), 0..5), "two sessions with a limit of 1 s for both");
    let [open, copy] = [("shop", -1), (&restoration.copy_name(), 0)].map(|(name, limit)| (name.to_owned(), limit, None));
    assert_eq!(sides(&mut administrator, &restoration).await?, [copy.clone(), open.clone()], "a database that could not be closed is open again");
    restoration.close(&server).await?;
    assert!(sides(&mut administrator, &restoration).await?.contains(&("shop".to_owned(), 0, None)), "a closed database");
    restoration.reopen(&server).await?;
    assert_eq!(sides(&mut administrator, &restoration).await?, [copy, open.clone()], "a database reopened beside its copy");
    restoration.undo(&server).await?;
    assert_eq!(sides(&mut administrator, &restoration).await?, [open], "the database without its copy");
    Ok(())
}
