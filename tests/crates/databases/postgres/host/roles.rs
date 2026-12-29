use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::join;
use itertools::iproduct;
use rstest::rstest;
use secrecy::SecretString;
use serde_json::json;
use sqlx::{AssertSqlSafe, Connection};
use zirbana_faults::{Fault, sweep, wire};
use zirbana_postgres::databases::{Acquisition, ServerPlan};
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::roles::{Budget, IssuedLogin, LoginSpec, RoleChange, RoleState};
use zirbana_postgres::schema::Declaration;
use zirbana_postgres::{DatabaseChange, DatabaseSpec, Demand, Hosting, PostgresError, Server, ServerSpec};
use zirbana_postgres_tests::{PASSWORD, SharedServer, login, oldest_server, sqlstate, unique, until};

use super::declared::{Declared, changes};
use crate::fixtures::database_spec;

// --- [FIXTURES] ------------------------------------------------------------------------

fn permitted<T>(outcome: Result<T, sqlx::Error>) -> Result<bool, sqlx::Error> {
    match sqlstate(outcome)?.as_deref() {
        None => Ok(true),
        Some("42501") => Ok(false),
        Some(other) => Err(sqlx::Error::Protocol(format!("SQLSTATE {other} in place of an answer about privileges"))),
    }
}

pub(super) async fn remaining(shared: &SharedServer, gone: &[&Declared<'_>]) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT name::text FROM (SELECT datname FROM pg_database UNION ALL SELECT rolname FROM pg_roles) held(name) WHERE name::text ^@ ANY($1::text[])")
        .bind(gone.iter().map(|declared| declared.name.as_str()).collect::<Vec<_>>())
        .fetch_all(&shared.connect("postgres"))
        .await
}

async fn retired(declared: &Declared<'_>) -> Result<(), PostgresError> {
    let recorded = [(declared.name.clone(), declared.roles.clone())];
    declared.server.reconcile(&ServerSpec { recorded: &recorded, credentials: &declared.credentials, .. }).await
}

const OBJECTS: &str = "
CREATE TABLE note (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, body text);
CREATE SEQUENCE ticket;
CREATE MATERIALIZED VIEW digest AS SELECT count(*) AS notes FROM note;
CREATE FUNCTION doubled(n int) RETURNS int IMMUTABLE LANGUAGE sql RETURN n * 2;
CREATE FUNCTION emptied() RETURNS void LANGUAGE sql AS 'DELETE FROM note';
CREATE FUNCTION elevated() RETURNS bigint STABLE SECURITY DEFINER LANGUAGE sql AS 'SELECT count(*) FROM note';
CREATE SCHEMA archive;
CREATE TABLE archive.note (body text);
";

const ACTIONS: [&str; 3] = [
    "SELECT FROM note; SELECT FROM digest; SELECT FROM archive.note; SELECT last_value FROM ticket; SELECT doubled(2); SELECT '[1]'::vector <-> '[2]'::vector",
    "INSERT INTO note (body) VALUES ('new'); UPDATE note SET body = 'changed'; DELETE FROM note; REFRESH MATERIALIZED VIEW digest; \
     SELECT nextval('ticket'); SELECT emptied(); SELECT elevated(); CREATE TEMPORARY TABLE scratch ()",
    "TRUNCATE note; SELECT setval('ticket', 7); CREATE TABLE mine (); CREATE SCHEMA mine; CREATE ROLE newcomer; \
     SELECT set_config('role', pg_get_userbyid(datdba), true) FROM pg_database WHERE datname = current_database()",
];

fn up_to(level: usize) -> BTreeSet<&'static str> { ACTIONS.into_iter().take(level).flat_map(|actions| actions.split("; ")).collect() }

async fn allowed(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> Result<BTreeSet<&'static str>, sqlx::Error> {
    let opened = login(port, role, password, database).await;
    let Ok(mut session) = opened else { return permitted(opened).map(|_| BTreeSet::new()) };
    let mut held = BTreeSet::new();
    for action in up_to(ACTIONS.len()) {
        let mut undone = session.begin_with("BEGIN READ WRITE").await?;
        let is_permitted = permitted(sqlx::raw_sql(action).execute(&mut *undone).await)?;
        undone.rollback().await?;
        held.extend(is_permitted.then_some(action));
    }
    session.close().await?;
    Ok(held)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Acquire(Acquisition),
    Retire,
    Drop,
}

const US: Option<&str> = Some("us");
const THEM: Option<&str> = Some("them");
const OWNERS: [Option<&str>; 3] = [US, THEM, None];

impl Operation {
    const ALL: [Self; 5] = [Self::Acquire(Acquisition::Create), Self::Acquire(Acquisition::Adopt), Self::Acquire(Acquisition::Read), Self::Retire, Self::Drop];

    fn is_barred(self, database: Option<&str>, roles: [Option<&str>; 2], is_password_known: bool) -> bool {
        let is_usable = roles.iter().all(|role| *role == US || role.is_none() && is_password_known);
        match self {
            Self::Acquire(Acquisition::Create) => database == THEM || !is_usable,
            Self::Acquire(Acquisition::Adopt) => database == THEM || roles.contains(&THEM),
            Self::Acquire(Acquisition::Read) => !is_usable,
            Self::Acquire(Acquisition::Retain { .. }) => false,
            Self::Retire => !roles.contains(&US),
            Self::Drop => database == THEM || roles != [US; 2],
        }
    }

    async fn run(self, declared: &Declared<'_>) -> Result<(), PostgresError> {
        match self {
            Self::Acquire(acquisition) => declared.reconcile(DatabaseSpec { acquisition, ..declared.spec() }).await,
            Self::Retire => retired(declared).await,
            Self::Drop => declared.dropped().await,
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DATABASES]

#[tokio::test]
async fn databases_we_cannot_have_are_named_and_their_neighbor_gets_all_but_a_larger_share() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let [taken, adopted, read, sound] = ["them", "us", "us", "us"].map(|owner| Declared::new(&shared, owner, &password));
    taken.reconcile(taken.spec()).await?;
    let databases = [taken.spec(), DatabaseSpec { acquisition: Acquisition::Adopt, ..adopted.spec() }, DatabaseSpec { acquisition: Acquisition::Read, ..read.spec() }, sound.spec()];
    let credentials = [&adopted, &read, &sound].into_iter().flat_map(|declared| declared.credentials.clone()).collect();
    let failed = sound.server.reconcile(&ServerSpec { databases: &databases, credentials: &credentials, .. }).await;
    let failure = failed.err().map_or_default(|failure| failure.to_string());
    assert_eq!([&taken, &adopted, &read, &sound].map(|declared| failure.contains(&declared.name)), [true, true, true, false], "databases named in `{failure}`");
    assert_eq!(remaining(&shared, &[&adopted, &read]).await?, [""; 0], "what the refused requests made");
    let left = sound.plan(sound.spec()).await?;
    let is_share = left.roles.values().flatten().all(|change| matches!(change, RoleChange::LimitConnections(_)))
        && left.databases.values().flatten().all(|change| matches!(change, DatabaseChange::SetTempFileLimit { .. }));
    assert!(is_share, "{left:?} of the neighbor on its own");
    sound.dropped().await?;
    Ok(taken.dropped().await?)
}

#[rstest]
#[tokio::test]
async fn a_database_cut_off_at_any_answer_is_finished_by_its_repeat_and_gone_after_a_drop(#[values(true, false)] is_wanted: bool) -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let swept = sweep(Fault::KilledAfter, 12, async |line| {
        let declared = Declared::new(&shared, "tests", &password);
        let (port, _proxy) = wire::postgres(format!("127.0.0.1:{}", shared.port), line).await?;
        let administrator = zirbana_postgres::Connection { port: NonZero::new(port).ok_or("the proxy has no port")?, ..declared.server.administrator };
        let through = Declared { server: Server { administrator, ..declared.server }, ..declared.clone() };
        let cut = line.until_killed(async {
            through.reconcile(through.spec()).await?;
            through.dropped().await
        });
        Box::pin(cut).await.transpose()?;
        let unfinished = format!("SELECT FROM pg_stat_activity WHERE state = 'active' AND pid <> pg_backend_pid() AND (datname = '{0}' OR strpos(query, '{0}') > 0)", declared.name);
        until(&shared.connect("postgres"), format!("NOT EXISTS ({unfinished})")).await?;
        if is_wanted {
            declared.reconcile(declared.spec()).await?;
            login(shared.port, &declared.roles.writer, &password, &declared.name).await?.close().await?;
            assert_eq!(declared.plan(declared.spec()).await?, ServerPlan::default(), "after the repeat, {line}");
        }
        declared.dropped().await?;
        assert_eq!(remaining(&shared, &[&declared]).await?, [""; 0], "after the drop, {line}");
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(())
}

// --- [GRANTS]

#[tokio::test]
async fn each_login_does_what_its_role_states_and_no_more_whatever_was_granted_or_revoked_by_hand() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared { extensions: BTreeMap::from([("vector".to_owned(), None)]), ..Declared::new(&shared, "tests", &password) };
    let [guest, stranger] = ["guests", "tests"].map(|owner| Declared::new(&shared, owner, &password));
    let (files, hazards) = (BTreeMap::from([(PathBuf::from("schema.sql"), OBJECTS.as_bytes().to_vec())]), BTreeSet::new());
    let owning = DatabaseSpec { schema: Some(Declaration { files: &files, allowed_hazards: &hazards, .. }.into()), ..declared.spec() };
    let reading = DatabaseSpec { name: &declared.name, acquisition: Acquisition::Read, ..guest.spec() };
    stranger.reconcile(stranger.spec()).await?;
    declared.reconcile(declared.spec()).await?;
    declared.reconcile(owning).await?;
    guest.reconcile(reading).await?;

    let (name, writer, reader, owner) = (&declared.name, &declared.roles.writer, &declared.roles.reader, &declared.roles.owner);
    let logins = async || {
        let of = async |role: &str| allowed(shared.port, role, &password, name).await;
        Ok::<_, sqlx::Error>([of(writer).await?, of(reader).await?, of(&guest.roles.writer).await?, of(&guest.roles.reader).await?, of(&stranger.roles.writer).await?])
    };
    let wanted = [2, 1, 2, 1, 0].map(up_to);
    assert_eq!(logins().await?, wanted, "what may be done by the writer and the reader, those of an app that reads the database, and another app");
    let widened = format!(
        "GRANT ALL ON DATABASE {name} TO PUBLIC; GRANT ALL ON SCHEMA public, archive TO PUBLIC; GRANT ALL ON ALL TABLES IN SCHEMA public, archive TO PUBLIC;
         GRANT ALL ON ALL SEQUENCES IN SCHEMA public TO PUBLIC; GRANT ALL ON ALL ROUTINES IN SCHEMA public TO PUBLIC; ALTER DEFAULT PRIVILEGES FOR ROLE {owner} GRANT ALL ON TABLES TO PUBLIC;
         GRANT UPDATE (body) ON note TO {reader}; GRANT ALL ON note TO {writer} WITH GRANT OPTION; SET ROLE {writer}; GRANT UPDATE ON note TO {reader}; RESET ROLE;
         ALTER ROLE {writer} CREATEROLE; ALTER ROLE {reader} CREATEROLE; GRANT {owner} TO {writer}, {reader}"
    );
    let narrowed = format!(
        "REVOKE ALL ON DATABASE {name} FROM {writer}, {reader}; REVOKE ALL ON SCHEMA public, archive FROM {writer}, {reader};
         REVOKE ALL ON ALL TABLES IN SCHEMA public, archive FROM {writer}, {reader};
         REVOKE ALL ON ALL SEQUENCES IN SCHEMA public FROM {writer}, {reader}; REVOKE ALL ON ALL ROUTINES IN SCHEMA public FROM {writer}, {reader};
         ALTER ROLE {reader} IN DATABASE {name} RESET ALL"
    );
    let pool = shared.connect(name);
    for (drift, reached) in [(widened, up_to(ACTIONS.len())), (narrowed, up_to(0))] {
        sqlx::raw_sql(AssertSqlSafe(drift.as_str())).execute(&pool).await?;
        let [written, read, .., visited] = logins().await?;
        assert_eq!((&written, &read, visited.is_empty()), (&reached, &reached, reached.is_empty()), "what each login may do after `{drift}`");
        declared.reconcile(owning).await?;
        assert_eq!(logins().await?, wanted, "what each login may do once `{drift}` is repaired");
        assert_eq!([declared.plan(owning).await?, guest.plan(reading).await?], <[ServerPlan; 2]>::default(), "the next plan of the owner, and of the app that reads");
    }
    let mut session = login(shared.port, reader, &password, name).await?;
    let bounds = "SELECT current_setting('default_transaction_read_only') = 'on' AND current_setting('temp_file_limit') <> '-1'";
    assert!(sqlx::query_scalar::<_, bool>(bounds).fetch_one(&mut session).await?, "a reader starts read-only and cannot fill the disk");
    for held in [&declared, &guest, &stranger] {
        held.dropped().await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_table_the_app_creates_itself_is_open_to_its_reader_at_once() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let (name, writer, reader) = (&declared.name, &declared.roles.writer, &declared.roles.reader);
    declared.reconcile(declared.spec()).await?;
    let drift = format!("ALTER DEFAULT PRIVILEGES FOR ROLE {writer} REVOKE SELECT ON TABLES FROM {reader}; ALTER DEFAULT PRIVILEGES FOR ROLE {writer} GRANT INSERT ON TABLES TO PUBLIC");
    sqlx::raw_sql(AssertSqlSafe(drift)).execute(&shared.connect(name)).await?;
    declared.reconcile(declared.spec()).await?;
    sqlx::raw_sql("CREATE TABLE visit ()").execute(&mut login(shared.port, writer, &password, name).await?).await?;
    let mut session = login(shared.port, reader, &password, name).await?;
    sqlx::raw_sql("SELECT FROM visit").execute(&mut session).await?;
    let is_writable = permitted(sqlx::raw_sql("BEGIN READ WRITE; INSERT INTO visit DEFAULT VALUES; COMMIT").execute(&mut session).await)?;
    assert!(!is_writable, "a reader writes to a table of its app");
    assert_eq!(declared.plan(declared.spec()).await?, ServerPlan::default(), "the plan after the app created a table");
    Ok(declared.dropped().await?)
}

// --- [LOGINS]

#[tokio::test]
async fn a_login_is_repaired_when_it_was_changed_left_alone_when_it_is_full_and_ended_when_it_retires() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let (writer, reader) = (&declared.roles.writer, &declared.roles.reader);
    let enter = async |role: &str| login(shared.port, role, &password, &declared.name).await;
    declared.reconcile(declared.spec()).await?;
    for change in ["PASSWORD 'by hand'", "VALID UNTIL '2001-01-01'", "NOLOGIN"] {
        shared.administer(format!("ALTER ROLE {writer} {change}")).await?;
        let changed = sqlstate(enter(writer).await)?;
        declared.reconcile(declared.spec()).await?;
        assert_eq!([changed.is_some(), sqlstate(enter(writer).await)?.is_some()], [true, false], "a refused login after `{change}`, and after the next reconcile");
    }
    let mut sessions = Vec::new();
    let refused = loop {
        match enter(reader).await {
            Ok(session) => sessions.push(session),
            Err(failure) => break sqlstate(Err::<(), _>(failure))?,
        }
    };
    assert_eq!(refused.as_deref(), Some("53300"), "one session past the {} of a reader", sessions.len());
    assert_eq!(declared.plan(declared.spec()).await?, ServerPlan::default(), "the plan beside {} open sessions", sessions.len());

    let mut app = enter(writer).await?;
    shared.administer(format!("ALTER ROLE {writer} NOLOGIN PASSWORD NULL")).await?;
    sqlx::raw_sql("SELECT 1").execute(&mut app).await?;
    retired(&declared).await?;
    assert!(sqlx::raw_sql("SELECT 1").execute(&mut app).await.err().is_some(), "a session outlives a retirement that was cut before it ended the sessions, and repeated");
    Ok(declared.dropped().await?)
}

// --- [MAINTENANCE]

#[tokio::test]
async fn text_sorted_by_an_older_locale_is_found_again_after_a_refresh_that_was_cut_and_repeated() -> Result<(), Box<dyn Error>> {
    const ITEMS: &str = "
        CREATE COLLATION house (provider = icu, locale = 'und');
        CREATE TYPE span AS RANGE (SUBTYPE = text, COLLATION = house);
        CREATE TABLE item (id int PRIMARY KEY, name text COLLATE house, label text, code text COLLATE house, spans span[], CONSTRAINT item_code EXCLUDE USING btree (code WITH =));
        CREATE INDEX item_name ON item (name);
        CREATE INDEX item_label ON item (label);
        CREATE INDEX item_spans ON item (spans);
        INSERT INTO item SELECT n, 'item' || n, 'label' || n, 'code' || n, ARRAY[span('item' || n, NULL)] FROM generate_series(1, 2000) n;";
    const UPGRADED: &str = "
        UPDATE pg_collation SET colllocale = 'und-u-kn-true', collversion = '1' WHERE collname = 'house';
        UPDATE pg_database SET datcollversion = '1' WHERE datname = current_database();";
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(declared.spec()).await?;
    let pool = shared.connect(&declared.name);
    let entered = async || login(shared.port, &declared.roles.writer, &password, &declared.name).await;
    let found = async || {
        let mut app = entered().await?;
        sqlx::raw_sql("SET enable_seqscan = off").execute(&mut app).await?;
        sqlx::query_scalar::<_, i64>("SELECT sum((SELECT count(*) FROM item WHERE name = 'item' || n))::bigint FROM generate_series(1, 2000) n").fetch_one(&mut app).await
    };
    let indexes = async || {
        let files = "SELECT relname::text, pg_relation_filenode(oid)::bigint FROM pg_class WHERE relkind = 'i' AND relnamespace = 'public'::regnamespace";
        sqlx::query_as::<_, (String, i64)>(files).fetch_all(&pool).await.map(BTreeSet::from_iter)
    };
    sqlx::raw_sql(ITEMS).execute(&mut entered().await?).await?;
    let before = indexes().await?;
    sqlx::raw_sql(UPGRADED).execute(&pool).await?;
    assert_ne!(found().await?, 2_000, "rows the older order still finds");

    let mut holder = pool.begin().await?;
    sqlx::raw_sql("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ; SELECT FROM pg_class").execute(&mut *holder).await?;
    let cutting = async {
        until(&pool, "EXISTS (SELECT FROM pg_index WHERE NOT indisvalid)").await?;
        sqlx::raw_sql("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = current_database() AND query LIKE 'REINDEX%'").execute(&pool).await?;
        Ok::<_, Box<dyn Error>>(holder.rollback().await?)
    };
    let (interrupted, cut) = tokio::join!(declared.reconcile(declared.spec()), cutting);
    cut.map_err(|late| format!("{late}, {interrupted:?}"))?;
    assert!(interrupted.err().is_some(), "a refresh whose session ended reports it");
    declared.reconcile(declared.spec()).await?;
    let (after, names) = (indexes().await?, |held: &BTreeSet<(String, i64)>| held.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>());
    assert_eq!((names(&after), names(&(&before & &after))), (names(&before), vec!["item_pkey".to_owned()]), "every index is there once, and those over text are new");
    assert_eq!(found().await?, 2_000, "rows found through the index");
    assert_eq!(declared.plan(declared.spec()).await?, ServerPlan::default(), "the next plan");
    Ok(declared.dropped().await?)
}

// --- [OWNERSHIP]

#[rstest]
#[tokio::test]
async fn no_operation_changes_what_another_owner_or_nobody_marked(#[values(US, THEM, None)] database: Option<&str>, #[values(true, false)] is_password_known: bool) -> Result<(), Box<dyn Error>> {
    const CATALOG: &str = "
        SELECT string_agg(jsonb_pretty(fact), E'\n' ORDER BY fact::text) FROM (
            SELECT to_jsonb(d) - '{datfrozenxid,datminmxid}'::text[] || jsonb_build_object('mark', shobj_description(oid, 'pg_database')) FROM pg_database d WHERE datname = $1
            UNION ALL SELECT to_jsonb(r) || jsonb_build_object('mark', shobj_description(oid, 'pg_authid')) FROM pg_authid r WHERE starts_with(rolname::text, $1)
            UNION ALL SELECT to_jsonb(s) FROM pg_db_role_setting s WHERE setdatabase = (SELECT oid FROM pg_database WHERE datname = $1)
        ) held(fact)";
    let (shared, password, other) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), SecretString::from("ours"));
    let theirs = Declared::new(&shared, "them", &password);
    theirs.reconcile(theirs.spec()).await?;
    let (name, writer, reader) = (&theirs.name, &theirs.roles.writer, &theirs.roles.reader);
    let credentials = theirs.roles.iter().map(|role| (role.to_owned(), if is_password_known { &password } else { &other })).collect();
    let rival = Declared { server: shared.server("us", &password), credentials, ..theirs.clone() };
    let administrator = shared.connect("postgres");
    let catalog = async || sqlx::query_scalar::<_, Option<String>>(CATALOG).bind(name).fetch_one(&administrator).await;
    for (writing, reading) in iproduct!(OWNERS, OWNERS) {
        for (object, owner) in [format!("DATABASE {name}"), format!("ROLE {writer}"), format!("ROLE {reader}")].into_iter().zip([database, writing, reading]) {
            let mark = owner.map_or_else(|| "NULL".to_owned(), |holder| format!("'{}'", json!({ "owner": holder })));
            shared.administer(format!("COMMENT ON {object} IS {mark}")).await?;
        }
        let before = catalog().await?;
        for operation in Operation::ALL.into_iter().filter(|operation| operation.is_barred(database, [writing, reading], is_password_known)) {
            let outcome = operation.run(&rival).await;
            let is_harmless = outcome.as_ref().map_or_else(|failure| failure.query().is_none(), |()| operation == Operation::Retire);
            assert!(is_harmless, "{operation:?} answers {outcome:?} where the writer is of {writing:?} and the reader of {reading:?}");
            assert_eq!(catalog().await?, before, "after {operation:?} where the writer is of {writing:?} and the reader of {reading:?}");
        }
    }
    shared.administer(format!("DROP DATABASE {name} WITH (FORCE)")).await?;
    Ok(shared.administer(format!("DROP ROLE {writer}, {reader}")).await?)
}

#[tokio::test]
async fn an_app_given_the_role_of_another_app_by_hand_loses_it_at_its_next_reconcile() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let [host, guest] = ["tests"; 2].map(|owner| Declared::new(&shared, owner, &password));
    for declared in [&host, &guest] {
        declared.reconcile(declared.spec()).await?;
    }
    let is_admitted = async || permitted(login(shared.port, &guest.roles.writer, &password, &host.name).await);
    shared.administer(format!("GRANT {} TO {}", host.roles.writer, guest.roles.writer)).await?;
    let before = is_admitted().await?;
    guest.reconcile(guest.spec()).await?;
    assert_eq!([before, is_admitted().await?], [true, false], "an app enters the database of its neighbor, before and after");
    host.dropped().await?;
    Ok(guest.dropped().await?)
}

#[rstest]
#[case::membership("GRANT")]
#[case::direct("GRANT CONNECT ON DATABASE")]
#[tokio::test]
async fn a_rotated_login_keeps_its_principal_and_leaves_a_neighbors_role(#[case] grant: &str) -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let [app, neighbor] = ["tests"; 2].map(|owner| Declared::new(&shared, owner, &password));
    for declared in [&app, &neighbor] {
        declared.reconcile(declared.spec()).await?;
    }
    let successor = format!("{}_next", app.name);
    let principal = &app.roles.writer;
    let issued = IssuedLogin { user: &successor, principal, password: &password, database: &app.name, .. };
    app.server.issue(&issued).await?;
    shared.administer(format!("{grant} {} TO {successor}", neighbor.name)).await?;
    app.server.issue(&issued).await?;
    let entered = async |database: &str| permitted(login(shared.port, &successor, &password, database).await);
    let access = [entered(&app.name).await?, entered(&neighbor.name).await?];
    app.server.remove_login(&successor).await?;
    app.dropped().await?;
    neighbor.dropped().await?;
    assert_eq!(access, [true, false]);
    Ok(())
}

#[tokio::test]
async fn an_issued_login_can_lose_its_password_or_membership_while_its_principal_stays_active() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let app = Declared::new(&shared, "tests", &password);
    app.reconcile(app.spec()).await?;
    let successor = format!("{}_next", app.name);
    let principal = app.roles.writer.as_str();
    let next = SecretString::from(unique("replacement"));
    let issued = IssuedLogin { user: &successor, principal, password: &next, database: &app.name, .. };
    app.server.issue(&issued).await?;
    let state = async |password: &SecretString| {
        let (observed, _) = app.server.observe(&ServerSpec { issued: &[IssuedLogin { password, ..issued }], .. }).await?;
        Ok::<_, PostgresError>(observed.issued.get(&successor).map(|role| role.state))
    };
    let active = state(&next).await?;
    let mismatch = state(&password).await?;
    shared.administer(format!("ALTER ROLE {successor} CONNECTION LIMIT 0")).await?;
    let blocked = state(&next).await?;
    app.server.issue(&issued).await?;
    login(shared.port, &successor, &next, &app.name).await?.close().await?;
    assert_eq!([blocked, state(&next).await?], [Some(RoleState::Disabled), Some(RoleState::Active)]);
    let recorded = [(app.name.clone(), app.roles.clone())];
    let (observed, _) = app.server.observe(&ServerSpec { recorded: &recorded, credentials: &BTreeMap::from([(principal.to_owned(), &next)]), .. }).await?;
    assert_eq!(observed.roles.get(principal).map(|role| role.state), Some(RoleState::PasswordMismatch));
    shared.administer(format!("REVOKE {principal} FROM {successor}")).await?;
    let revoked = state(&next).await?;
    shared.administer(format!("ALTER ROLE {successor} NOLOGIN")).await?;
    let disabled = state(&next).await?;
    let standby = permitted(login(shared.port, principal, &password, &app.name).await)?;
    app.server.remove_login(&successor).await?;
    let dropped = state(&next).await?;
    app.dropped().await?;
    assert_eq!([active, mismatch, revoked, disabled, dropped], [Some(RoleState::Active), Some(RoleState::PasswordMismatch), Some(RoleState::MembershipMismatch), Some(RoleState::Disabled), None]);
    assert!(standby);
    Ok(())
}

#[tokio::test]
async fn an_editor_changes_rows_alone_and_issued_logins_outlive_those_of_their_app() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let app = Declared::new(&shared, "tests", &password);
    let (name, roles) = (&app.name, &app.roles);
    app.reconcile(app.spec()).await?;
    let users @ [editing, reading] = &["editing", "reading"].map(|purpose| format!("{name}_{purpose}"));
    let issued = [(editing, &roles.editor, Budget::Own(Demand::default())), (reading, &roles.reader, Budget::Reader(editing))];
    let issued = issued.map(|(user, principal, budget)| IssuedLogin { user, principal, password: &password, database: name, budget });
    let retaining = [DatabaseSpec { acquisition: Acquisition::Retain { schema: false }, ..app.spec() }];
    app.server.reconcile(&ServerSpec { databases: &retaining, issued: &issued, credentials: &app.credentials, .. }).await?;
    let enter = async |role: &str| login(shared.port, role, &password, name).await;
    sqlx::raw_sql("CREATE TABLE note (id int PRIMARY KEY, body text); INSERT INTO note VALUES (1, 'first')").execute(&mut enter(&roles.writer).await?).await?;
    sqlx::raw_sql("CREATE SCHEMA observed; CREATE TABLE observed.job ()").execute(&shared.connect(name)).await?;
    let attempts = [
        ("INSERT INTO note VALUES (2, 'second')", true),
        ("UPDATE note SET body = 'changed' WHERE id = 2", true),
        ("DELETE FROM note WHERE id = 2", true),
        ("TRUNCATE note", false),
        ("DROP TABLE note", false),
        ("CREATE TABLE other ()", false),
        ("SELECT FROM observed.job", false),
    ];
    let mut editor = enter(editing).await?;
    for (statement, is_allowed) in attempts {
        assert_eq!(permitted(sqlx::raw_sql(statement).execute(&mut editor).await)?, is_allowed, "whether an editor may run `{statement}`");
    }

    let recorded = [(name.clone(), roles.clone())];
    let retained = ServerSpec { recorded: &recorded, issued: &issued, credentials: &app.credentials, .. };
    app.server.reconcile(&retained).await?;
    assert_eq!(sqlstate(enter(&roles.writer).await)?.as_deref(), Some("28P01"), "the login of an app that is gone");
    sqlx::raw_sql("UPDATE note SET body = 'edited'").execute(&mut enter(editing).await?).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_one(&mut enter(reading).await?).await?, "edited", "what a reader finds after the app is gone");
    let (observed, _) = app.server.observe(&retained).await?;
    let (plan, _) = app.server.plan(&retained, &observed, BTreeMap::new()).await;
    let held = users.each_ref().map(|user| observed.issued.get(user).map(|role| (role.state, role.connection_limit)));
    assert_eq!(held, users.each_ref().map(|user| Some((RoleState::Active, *plan.logins.get(user)?))), "state and connections of both logins");
    app.server.drop_databases(&retained).await?;
    assert_eq!(remaining(&shared, &[&app]).await?, [""; 0], "after the drop of the database");
    Ok(())
}

#[tokio::test]
async fn an_administrator_who_is_no_superuser_manages_a_database_and_every_kind_of_login() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let administrator = unique("administrator").replace('-', "_");
    shared.administer(format!("CREATE ROLE {administrator} LOGIN CREATEDB CREATEROLE PASSWORD '{PASSWORD}'")).await?;
    let app = Declared::new(&shared, "tests", &password);
    let connection = zirbana_postgres::Connection { user: &administrator, ..app.server.administrator };
    let app = Declared { server: Server { administrator: connection, hosting: Hosting::Managed, ..app.server }, ..app };
    let (name, roles) = (&app.name, &app.roles);
    app.reconcile(app.spec()).await?;
    assert_eq!(app.plan(app.spec()).await?, ServerPlan::default(), "a second plan");

    let [successor, guest] = ["successor", "guest"].map(|purpose| format!("{name}_{purpose}"));
    let rotated = IssuedLogin { user: &successor, principal: &roles.writer, password: &password, database: name, .. };
    app.server.issue(&rotated).await?;
    let mut session = login(shared.port, &successor, &password, name).await?;
    sqlx::raw_sql("CREATE TABLE note (body text)").execute(&mut session).await?;
    let issued = [rotated, IssuedLogin { user: &guest, principal: &roles.editor, budget: Budget::Own(Demand::default()), ..rotated }];
    app.server.reconcile(&ServerSpec { databases: &[app.spec()], issued: &issued, credentials: &app.credentials, .. }).await?;
    sqlx::raw_sql("INSERT INTO note VALUES ('of a guest')").execute(&mut login(shared.port, &guest, &password, name).await?).await?;

    let recorded = [(name.clone(), roles.clone())];
    let retained = ServerSpec { recorded: &recorded, issued: &issued, credentials: &app.credentials, .. };
    app.server.reconcile(&retained).await?;
    assert!(session.ping().await.is_err(), "the session of a login that is gone");
    let mut admitted = Vec::new();
    for role in [&roles.writer, &roles.reader, &successor, &guest] {
        admitted.push(sqlstate(login(shared.port, role, &password, name).await)?.is_none());
    }
    assert_eq!(admitted, [false, false, false, true], "logins of the writer, the reader, the successor and the guest once the app is gone");
    app.server.drop_databases(&retained).await?;
    assert_eq!(remaining(&shared, &[&app]).await?, [""; 0], "after the drop of the database");
    Ok(())
}

#[tokio::test]
async fn an_unmarked_mover_is_refused_when_retained_work_requires_it_after_observation() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let app = Declared::new(&shared, "tests", &password);
    let mover = format!("{}_mover", app.name);
    app.reconcile(app.spec()).await?;
    shared.administer(format!("CREATE ROLE {mover} LOGIN")).await?;
    let recorded = [(app.name.clone(), RoleNames { additional: vec![mover.clone()], ..app.roles.clone() })];
    let retained = ServerSpec { recorded: &recorded, credentials: &app.credentials, .. };
    let (observed, unread) = app.server.observe(&retained).await?;
    let login = LoginSpec { role: &mover, direct_connections: 1, pooled_clients: BTreeMap::from([(app.name.as_str(), 1)]) };
    let (plan, failures) = app.server.plan(&ServerSpec { logins: &[login], ..retained }, &observed, unread).await;
    shared.administer(format!("DROP ROLE {mover}")).await?;
    app.dropped().await?;
    assert_matches!(failures.get(&app.name), Some(PostgresError::Refused { .. }));
    assert!(!plan.roles.contains_key(&mover));
    Ok(())
}

#[tokio::test]
async fn a_database_adopted_from_a_role_named_as_our_owner_can_be_dropped() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "us", &password);
    let (name, former) = (&declared.name, &declared.roles.owner);
    shared.administer(format!("CREATE ROLE {former} LOGIN PASSWORD 'by hand'")).await?;
    shared.administer(format!("CREATE DATABASE {name} OWNER {former}")).await?;
    sqlx::raw_sql(AssertSqlSafe(format!("SET ROLE {former}; CREATE TABLE note (); GRANT SELECT ON note TO {former}"))).execute(&shared.connect(name)).await?;
    declared.reconcile(DatabaseSpec { acquisition: Acquisition::Adopt, ..declared.spec() }).await?;
    declared.dropped().await?;
    assert_eq!(remaining(&shared, &[&declared]).await?, [""; 0]);
    Ok(())
}

#[tokio::test]
async fn a_role_of_somebody_else_that_we_never_used_stays_and_blocks_no_drop() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let [declared, absent] = ["us"; 2].map(|owner| Declared::new(&shared, owner, &password));
    let (owner, writer) = (&declared.roles.owner, &absent.roles.writer);
    shared.administer(format!("CREATE ROLE {owner}; CREATE ROLE {writer}")).await?;
    declared.reconcile(declared.spec()).await?;
    for (dropped, theirs) in [(&declared, owner), (&absent, writer)] {
        let outcome = dropped.dropped().await;
        assert_eq!((outcome.map_err(|failure| failure.to_string()), remaining(&shared, &[dropped]).await?), (Ok(()), vec![theirs.clone()]));
    }
    Ok(shared.administer(format!("DROP ROLE {owner}, {writer}")).await?)
}

#[tokio::test]
async fn a_role_of_somebody_else_named_as_our_editor_gets_no_right_on_the_database() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "us", &password);
    let stranger = &declared.roles.editor;
    shared.administer(format!("CREATE ROLE {stranger} LOGIN PASSWORD '{PASSWORD}'")).await?;
    declared.reconcile(declared.spec()).await?;
    let is_admitted = permitted(login(shared.port, stranger, &password, &declared.name).await)?;
    declared.dropped().await?;
    shared.administer(format!("DROP ROLE {stranger}")).await?;
    assert!(!is_admitted, "the role enters a database for its name alone");
    Ok(())
}

#[tokio::test]
async fn a_server_of_the_oldest_version_takes_back_what_was_granted_by_hand() -> Result<(), Box<dyn Error>> {
    const DRIFT: &str = "CREATE TABLE note (); ALTER TABLE note OWNER TO app; GRANT ALL ON note TO PUBLIC; GRANT CONNECT ON DATABASE neighbor TO app, app_next";
    let (port, password) = (oldest_server()?, SecretString::from(PASSWORD));
    let enter = async |role: &str, database: &str| login(port, role, &password, database).await;
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE ROLE administrator LOGIN CREATEDB CREATEROLE PASSWORD '{PASSWORD}'"))).execute(&mut enter("postgres", "postgres").await?).await?;
    let administrator = zirbana_postgres::Connection { port, user: "administrator", password: &password, .. };
    let server = Server { administrator, hosting: Hosting::Managed, owner: "tests", concurrency: NonZero::<usize>::MIN, .. };
    let roles = ["app", "neighbor"].map(RoleNames::derived);
    let databases = roles.each_ref().map(database_spec);
    let credentials = roles.iter().flat_map(RoleNames::iter).map(|role| (role.to_owned(), &password)).collect();
    let issued = [IssuedLogin { user: "app_next", principal: "app", password: &password, database: "app", .. }];
    let spec = ServerSpec { databases: &databases, issued: &issued, credentials: &credentials, .. };
    server.reconcile(&spec).await?;
    sqlx::raw_sql(DRIFT).execute(&mut enter("postgres", "app").await?).await?;
    let admitted = async || Ok::<_, sqlx::Error>([permitted(enter("app", "neighbor").await)?, permitted(enter("app_next", "neighbor").await)?]);
    let before = admitted().await?;
    server.reconcile(&spec).await?;
    assert_eq!([before, admitted().await?], [[true; 2], [false; 2]], "whether an app and its issued login enter the database of a neighbor, before and after");
    assert_eq!(changes(&server, &spec).await?, ServerPlan::default(), "the next plan, where a table was open to everyone");
    Ok(())
}

#[tokio::test]
async fn an_app_that_reads_and_a_sender_without_a_database_lose_a_role_given_by_hand() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let [host, neighbor, guest] = ["tests"; 3].map(|owner| Declared::new(&shared, owner, &password));
    let sender = unique("sender").replace('-', "_");
    let credentials = guest.credentials.clone().into_iter().chain([(sender.clone(), &password)]).collect();
    let logins = [LoginSpec { role: &sender, direct_connections: 1, pooled_clients: BTreeMap::new() }];
    let reading = [DatabaseSpec { name: &host.name, acquisition: Acquisition::Read, ..guest.spec() }];
    for declared in [&host, &neighbor] {
        declared.reconcile(declared.spec()).await?;
    }
    let spec = ServerSpec { databases: &reading, logins: &logins, credentials: &credentials, .. };
    let settle = async || guest.server.reconcile(&spec).await;
    settle().await?;
    shared.administer(format!("GRANT {} TO {}, {sender}", neighbor.roles.writer, guest.roles.writer)).await?;
    settle().await?;
    let admitted = async |role: &str| permitted(login(shared.port, role, &password, &neighbor.name).await);
    let left = [admitted(&guest.roles.writer).await?, admitted(&sender).await?];
    let retiring = ServerSpec { logins: &[], recorded_logins: &[&sender], ..spec };
    guest.server.reconcile(&retiring).await?;
    let can_login = sqlx::query_scalar::<_, bool>("SELECT rolcanlogin FROM pg_catalog.pg_roles WHERE rolname = $1");
    assert!(!can_login.bind(&sender).fetch_one(&shared.connect("postgres")).await?);
    login(shared.port, &guest.roles.writer, &password, &host.name).await?.close().await?;
    shared.administer(format!("DROP ROLE {sender}")).await?;
    assert_eq!(left, [false, false], "the reading app, and the sender");
    for declared in [&guest, &host, &neighbor] {
        declared.dropped().await?;
    }
    Ok(())
}

#[tokio::test]
async fn an_app_leaves_the_database_it_read_and_stays_whole_while_it_owns_a_table_there() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let [host, guest] = ["tests"; 2].map(|owner| Declared::new(&shared, owner, &password));
    host.reconcile(host.spec()).await?;
    sqlx::raw_sql("CREATE TABLE note ()").execute(&mut login(shared.port, &host.roles.writer, &password, &host.name).await?).await?;
    guest.reconcile(DatabaseSpec { name: &host.name, acquisition: Acquisition::Read, ..guest.spec() }).await?;
    let pool = shared.connect(&host.name);
    let (writer, reader) = (&guest.roles.writer, &guest.roles.reader);
    let held = format!(
        "ALTER TABLE note OWNER TO {writer}; ALTER DEFAULT PRIVILEGES FOR ROLE {writer} GRANT SELECT ON TABLES TO {reader};
         CREATE EXTENSION postgres_fdw; CREATE SERVER other FOREIGN DATA WRAPPER postgres_fdw; CREATE USER MAPPING FOR {writer} SERVER other"
    );
    sqlx::raw_sql(AssertSqlSafe(held)).execute(&pool).await?;
    let before = remaining(&shared, &[&guest]).await?;
    assert!(guest.dropped().await.is_err_and(|refused| refused.query().is_none()), "a table of another database belongs to the app");
    assert_eq!(remaining(&shared, &[&guest]).await?, before, "after the refusal");
    sqlx::raw_sql(AssertSqlSafe(format!("ALTER TABLE note OWNER TO {}", host.roles.writer))).execute(&pool).await?;
    let dropped = guest.dropped().await;
    assert_eq!((dropped.map_err(|failure| failure.to_string()), remaining(&shared, &[&guest]).await?), (Ok(()), Vec::new()));
    Ok(host.dropped().await?)
}

#[rstest]
#[case::relations_routines_and_types(
    "CREATE SCHEMA shop; CREATE TYPE shop.mood AS ENUM ('good'); CREATE DOMAIN shop.amount AS int CHECK (VALUE > 0); CREATE TYPE shop.parcel AS (weight int); CREATE SEQUENCE shop.ticket;
     CREATE TABLE shop.sale (id bigint GENERATED ALWAYS AS IDENTITY, day int NOT NULL, total shop.amount) PARTITION BY RANGE (day); CREATE TABLE shop.sale_1 PARTITION OF shop.sale DEFAULT;
     CREATE VIEW shop.recent AS SELECT * FROM shop.sale; CREATE MATERIALIZED VIEW shop.daily AS SELECT * FROM shop.sale;
     CREATE FUNCTION shop.one() RETURNS int LANGUAGE sql RETURN 1; CREATE PROCEDURE shop.clear() LANGUAGE sql AS 'DELETE FROM shop.sale';
     CREATE AGGREGATE shop.summed(int) (SFUNC = int4pl, STYPE = int)"
)]
#[case::a_large_object_statistics_and_a_collation(
    "SELECT lo_from_bytea(0, 'a photo'); CREATE TABLE sale (day int, total int); CREATE STATISTICS spread ON day, total FROM sale; CREATE COLLATION house FROM \"C\""
)]
#[case::a_table_whose_app_deadlocks_with_the_adoption("CREATE TABLE sale (id bigint GENERATED ALWAYS AS IDENTITY)", ["SELECT nextval('sale_id_seq')", "INSERT INTO sale DEFAULT VALUES"])]
#[case::search_and_operators(
    "CREATE TEXT SEARCH DICTIONARY plain (TEMPLATE = simple); CREATE TEXT SEARCH CONFIGURATION plain (COPY = simple); CREATE CONVERSION latin FOR 'LATIN1' TO 'UTF8' FROM iso8859_1_to_utf8;
     CREATE FUNCTION near(int, int) RETURNS boolean IMMUTABLE LANGUAGE sql RETURN abs($1 - $2) < 2; CREATE OPERATOR ~~~ (LEFTARG = int, RIGHTARG = int, FUNCTION = near)"
)]
#[case::a_publication_and_a_policy("CREATE TABLE sale (day int); CREATE POLICY mine ON sale TO CURRENT_USER USING (true); CREATE PUBLICATION sales FOR TABLE sale")]
#[case::grants_beyond_its_own_objects(
    "RESET ROLE; CREATE EXTENSION postgres_fdw; CREATE SERVER other FOREIGN DATA WRAPPER postgres_fdw; CREATE USER MAPPING FOR FORMER SERVER other;
     GRANT USAGE ON FOREIGN SERVER other TO FORMER; GRANT USAGE ON FOREIGN DATA WRAPPER postgres_fdw TO FORMER; GRANT EXECUTE ON FUNCTION postgres_fdw_handler() TO FORMER;
     CREATE TYPE mood AS ENUM ('good'); GRANT USAGE ON TYPE mood TO FORMER; SELECT lo_from_bytea(7, 'a photo'); GRANT SELECT ON LARGE OBJECT 7 TO FORMER;
     GRANT EXECUTE ON FUNCTION pg_ls_waldir() TO FORMER"
)]
#[case::a_grant_on_a_type("CREATE TYPE mood AS ENUM ('good'); REVOKE ALL ON TYPE mood FROM PUBLIC; GRANT USAGE ON TYPE mood TO CURRENT_USER; REVOKE USAGE ON LANGUAGE sql FROM PUBLIC")]
#[tokio::test]
async fn an_adopted_database_leaves_its_former_owner_nothing(#[case] objects: &str, #[case(opt)] app: Option<[&'static str; 2]>) -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let (declared, former) = (Declared::new(&shared, "us", &password), unique("former").replace('-', "_"));
    let (name, writer) = (&declared.name, &declared.roles.writer);
    shared.administer(format!("CREATE ROLE {former}; CREATE ROLE {writer} LOGIN PASSWORD 'by hand'")).await?;
    shared.administer(format!("CREATE DATABASE {name} OWNER {former}")).await?;
    let pool = shared.connect(name);
    sqlx::raw_sql(AssertSqlSafe(format!("SET ROLE {former}; {}; RESET ROLE", objects.replace("FORMER", &former)))).execute(&pool).await?;
    let adopting = DatabaseSpec { acquisition: Acquisition::Adopt, ..declared.spec() };
    match app {
        None => declared.reconcile(adopting).await?,
        Some([held, wanted]) => {
            let mut open = pool.begin().await?;
            sqlx::raw_sql(AssertSqlSafe(format!("SET LOCAL deadlock_timeout = '1h'; {held}"))).execute(&mut *open).await?;
            let writing = async {
                until(&pool, "EXISTS (SELECT FROM pg_locks JOIN pg_database held ON held.oid = database WHERE datname = current_database() AND NOT granted)").await?;
                sqlx::raw_sql(wanted).execute(&mut *open).await?;
                Ok::<_, Box<dyn Error>>(open.commit().await?)
            };
            let (adopted, written) = join(declared.reconcile(adopting), writing).await;
            adopted?;
            written?;
            until(&pool, "(SELECT deadlocks > 0 FROM pg_stat_database WHERE datname = current_database())").await?;
        }
    }
    sqlx::raw_sql(AssertSqlSafe(format!("DROP ROLE {former}"))).execute(&pool).await?;
    login(shared.port, writer, &password, name).await?.close().await?;
    assert_eq!([declared.plan(adopting).await?, declared.plan(declared.spec()).await?], <[ServerPlan; 2]>::default(), "a second adoption, and the database as our own");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_user_mapping_goes_to_the_writer_with_its_password_whatever_its_server_is_called() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let (declared, former) = (Declared::new(&shared, "us", &password), unique("former").replace('-', "_"));
    shared.administer(format!("CREATE ROLE {former}")).await?;
    shared.administer(format!("CREATE DATABASE {} OWNER {former}", declared.name)).await?;
    let pool = shared.connect(&declared.name);
    let mapped = format!(
        r#"CREATE EXTENSION postgres_fdw; CREATE SERVER other FOREIGN DATA WRAPPER postgres_fdw; CREATE SERVER "it's $do$" FOREIGN DATA WRAPPER postgres_fdw;
           CREATE USER MAPPING FOR {former} SERVER other OPTIONS (user 'a b', password E'x=\'y\\z'); CREATE USER MAPPING FOR {former} SERVER "it's $do$""#
    );
    sqlx::raw_sql(AssertSqlSafe(mapped)).execute(&pool).await?;
    declared.reconcile(DatabaseSpec { acquisition: Acquisition::Adopt, ..declared.spec() }).await?;
    shared.administer(format!("DROP ROLE {former}")).await?;
    let mappings = "SELECT usename::text, umoptions FROM pg_user_mappings ORDER BY srvname = 'other'";
    let held = sqlx::query_as::<_, (String, Option<Vec<String>>)>(mappings).fetch_all(&pool).await?;
    let options = [None, Some(["user=a b", r"password=x='y\z"].map(str::to_owned).to_vec())];
    assert_eq!(held, options.map(|stated| (declared.roles.writer.clone(), stated)), "the mapping of the oddly named server, and the one with a password");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn an_app_given_its_own_database_leaves_the_one_it_read() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let [host, guest] = ["tests"; 2].map(|owner| Declared::new(&shared, owner, &password));
    host.reconcile(host.spec()).await?;
    guest.reconcile(DatabaseSpec { name: &host.name, acquisition: Acquisition::Read, ..guest.spec() }).await?;
    let (writer, own) = (&guest.roles.writer, unique("own").replace('-', "_"));
    shared.administer(format!("CREATE DATABASE {own} OWNER {writer}")).await?;
    shared.administer(format!("REVOKE ALL ON DATABASE {own} FROM PUBLIC")).await?;
    guest.reconcile(guest.spec()).await?;
    let admitted = async |database: &str| permitted(login(shared.port, writer, &password, database).await);
    let held = [admitted(&host.name).await?, admitted(&own).await?, admitted(&guest.name).await?];
    assert_eq!(held, [false, true, true], "the database the app read before, one it owns that no declaration names, and the one it was given");
    assert_eq!(guest.plan(guest.spec()).await?, ServerPlan::default(), "the next plan");
    shared.administer(format!("DROP DATABASE {own} WITH (FORCE)")).await?;
    host.dropped().await?;
    Ok(guest.dropped().await?)
}
