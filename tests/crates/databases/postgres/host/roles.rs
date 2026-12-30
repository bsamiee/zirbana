use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::join;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use sqlx::{AssertSqlSafe, Connection};
use zirbana_faults::{Fault, sweep, wire};
use zirbana_postgres::databases::{Acquisition, DatabaseChanges, DatabaseRefusal, LoginChange, Refusal, Subject};
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::roles::{Attribute, Client, Excess, IssuedLogin, LoginSpec, LoginState, ManagedRole, PooledLogin, Role, RoleChange, RoleUse};
use zirbana_postgres::schema::{Declaration, Desired};
use zirbana_postgres::{DatabaseSpec, Demand, Hosting, PostgresError, Server, ServerSpec};
use zirbana_postgres_tests::{PASSWORD, SharedServer, cut_at_each_statement, login, oldest_server, sqlstate, unique, until};

use super::declared::{Declared, changes, left, settle};
use crate::fixtures::database_spec;

// --- [FIXTURES] ------------------------------------------------------------------------

fn permitted<T>(outcome: Result<T, sqlx::Error>) -> Result<bool, sqlx::Error> {
    match sqlstate(outcome)?.as_deref() {
        None => Ok(true),
        Some("42501") => Ok(false),
        Some(other) => Err(sqlx::Error::Protocol(format!("SQLSTATE {other} in place of an answer about privileges"))),
    }
}

pub(super) async fn remaining(shared: &SharedServer, dropped: &[&Declared<'_>]) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT name::text FROM (SELECT datname FROM pg_database UNION ALL SELECT rolname FROM pg_roles) objects(name) WHERE name::text ^@ ANY($1::text[])")
        .bind(dropped.iter().map(|declared| declared.name.as_str()).collect::<Vec<_>>())
        .fetch_all(&shared.connect("postgres"))
        .await
}

impl<'declared> Declared<'declared> {
    fn administered_by(self, administrator: &'declared str) -> Self {
        let connection = zirbana_postgres::Connection { user: administrator, ..self.server.administrator };
        Self { server: Server { administrator: connection, hosting: Hosting::Managed, container: None, ..self.server }, ..self }
    }
}

async fn retire(declared: &Declared<'_>) -> Result<(), PostgresError> {
    let recorded = [(declared.name.clone(), declared.roles.clone())];
    settle(&declared.server, &ServerSpec { recorded: &recorded, credentials: &declared.credentials, .. }).await
}

async fn supplied_administrator(shared: &SharedServer) -> Result<String, sqlx::Error> {
    let administrator = unique("administrator").replace('-', "_");
    shared.administer(format!("CREATE ROLE {administrator} LOGIN CREATEDB CREATEROLE PASSWORD '{PASSWORD}'")).await.map(|()| administrator)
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
    let mut permissions = BTreeSet::new();
    for action in up_to(ACTIONS.len()) {
        let mut transaction = session.begin_with("BEGIN READ WRITE").await?;
        let is_permitted = permitted(sqlx::raw_sql(action).execute(&mut *transaction).await)?;
        transaction.rollback().await?;
        permissions.extend(is_permitted.then_some(action));
    }
    session.close().await?;
    Ok(permissions)
}

const US: Option<&str> = Some("us");
const THEM: Option<&str> = Some("them");

#[derive(Debug, Clone, Copy)]
enum Operation {
    Acquire(Acquisition),
    Retire,
    Drop,
}

impl Operation {
    async fn run(self, declared: &Declared<'_>) -> Result<(), PostgresError> {
        match self {
            Self::Acquire(acquisition) => declared.reconcile(DatabaseSpec { acquisition, ..declared.spec() }).await,
            Self::Retire => retire(declared).await,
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
    let spec = ServerSpec { databases: &databases, credentials: &credentials, .. };
    let plan = sound.server.plan(&spec, sound.server.observe(&spec).await?).await;
    assert_eq!(plan.refused.into_keys().collect::<BTreeSet<_>>(), [&taken, &adopted, &read].map(|declared| Subject::Database(declared.name.clone())).into(), "what the plan refuses");
    assert_matches!(sound.server.reconcile(&spec).await, Err(PostgresError::Independent(refusals)) if refusals.len().get() == 3);
    assert_eq!(remaining(&shared, &[&adopted, &read]).await?, [""; 0], "what the refused requests made");
    let databases = [sound.spec()];
    let spec = sound.server_spec(&databases);
    let plan = changes(&sound.server, &spec).await?;
    let is_share = plan.roles.values().flatten().all(|change| matches!(change, RoleChange::LimitConnections(_)))
        && plan.databases.values().all(|database| database.creation.is_none() && DatabaseChanges { temp_file_limit: None, ..database.changes.clone() } == DatabaseChanges::default());
    assert!(is_share, "{plan:?} of the neighbor on its own");
    sound.dropped().await?;
    Ok(taken.dropped().await?)
}

#[rstest]
#[tokio::test]
async fn a_database_cut_off_at_any_answer_is_finished_by_its_repeat_and_gone_after_a_drop(#[values(true, false)] is_wanted: bool) -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let swept = sweep(Fault::CrashAfter, 12, async |point| {
        let declared = Declared::new(&shared, "tests", &password);
        let (port, _proxy) = wire::postgres(format!("127.0.0.1:{}", shared.port), point).await?;
        let administrator = zirbana_postgres::Connection { port: NonZero::new(port).ok_or("the proxy has no port")?, ..declared.server.administrator };
        let through = Declared { server: Server { administrator, ..declared.server }, ..declared.clone() };
        let cut = point.run(async {
            through.reconcile(through.spec()).await?;
            through.dropped().await
        });
        Box::pin(cut).await.transpose()?;
        let unfinished = format!("SELECT FROM pg_stat_activity WHERE state = 'active' AND pid <> pg_backend_pid() AND (datname = '{0}' OR strpos(query, '{0}') > 0)", declared.name);
        until(&shared.connect("postgres"), format!("NOT EXISTS ({unfinished})")).await?;
        if is_wanted {
            declared.reconcile(declared.spec()).await?;
            login(shared.port, &declared.roles.writer, &password, &declared.name).await?.close().await?;
            assert_eq!(declared.left(declared.spec()).await?, None, "after the repeat, {point}");
        }
        declared.dropped().await?;
        assert_eq!(remaining(&shared, &[&declared]).await?, [""; 0], "after the drop, {point}");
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
    let schema = Desired::Declared { declaration: Declaration { files: &files, allowed_hazards: &hazards, .. }, evaluation: shared.evaluation() };
    let owning = DatabaseSpec { schema: Some(schema), ..declared.spec() };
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
    let expected = [2, 1, 2, 1, 0].map(up_to);
    assert_eq!(logins().await?, expected, "what may be done by the writer and the reader, those of an app that reads the database, and another app");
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
        assert_eq!(logins().await?, expected, "what each login may do once `{drift}` is repaired");
        assert_eq!([declared.left(owning).await?, guest.left(reading).await?], [None, None], "the next plan of the owner, and of the app that reads");
    }
    let mut session = login(shared.port, reader, &password, name).await?;
    let bounds = "SELECT current_setting('default_transaction_read_only') = 'on' AND current_setting('temp_file_limit') <> '-1'";
    assert!(sqlx::query_scalar::<_, bool>(bounds).fetch_one(&mut session).await?, "a reader starts read-only and cannot fill the disk");
    for database in [&declared, &guest, &stranger] {
        database.dropped().await?;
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
    sqlx::raw_sql("CREATE SCHEMA schema_versions; CREATE TABLE schema_versions.version ()").execute(&mut login(shared.port, writer, &password, name).await?).await?;
    declared.reconcile(declared.spec()).await?;
    let mut session = login(shared.port, reader, &password, name).await?;
    assert!(!permitted(sqlx::raw_sql("SELECT FROM schema_versions.version").execute(&mut session).await)?, "a reader reads what the library records of the schema");
    assert_eq!(declared.left(declared.spec()).await?, None, "the plan after the app created a table");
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
    assert_eq!(declared.left(declared.spec()).await?, None, "the plan beside {} open sessions", sessions.len());

    let mut app = enter(writer).await?;
    shared.administer(format!("ALTER ROLE {writer} NOLOGIN PASSWORD NULL")).await?;
    sqlx::raw_sql("SELECT 1").execute(&mut app).await?;
    retire(&declared).await?;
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
    let matches = async || {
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
    assert_ne!(matches().await?, 2_000, "rows the older order still finds");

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
    let (after, names) = (indexes().await?, |indexes: &BTreeSet<(String, i64)>| indexes.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>());
    assert_eq!((names(&after), names(&(&before & &after))), (names(&before), vec!["item_pkey".to_owned()]), "every index is there once, and those over text are new");
    assert_eq!(matches().await?, 2_000, "rows found through the index");
    assert_eq!(declared.left(declared.spec()).await?, None, "the next plan");
    Ok(declared.dropped().await?)
}

// --- [OWNERSHIP]

#[rstest]
#[case::creation_over_a_database_of_another(Operation::Acquire(Acquisition::Create), [THEM, US, US], Some(0))]
#[case::creation_over_a_database_made_by_hand(Operation::Acquire(Acquisition::Create), [None, US, US], Some(0))]
#[case::creation_with_the_writer_of_another(Operation::Acquire(Acquisition::Create), [US, THEM, US], Some(1))]
#[case::creation_with_an_unmarked_reader(Operation::Acquire(Acquisition::Create), [US, US, None], Some(2))]
#[case::adoption_of_a_database_of_another(Operation::Acquire(Acquisition::Adopt), [THEM, US, US], Some(0))]
#[case::adoption_with_the_writer_of_another(Operation::Acquire(Acquisition::Adopt), [None, THEM, None], Some(1))]
#[case::reading_with_an_unmarked_writer(Operation::Acquire(Acquisition::Read), [THEM, None, US], Some(1))]
#[case::reading_with_the_reader_of_another(Operation::Acquire(Acquisition::Read), [THEM, US, THEM], Some(2))]
#[case::retirement_of_logins_we_never_marked(Operation::Retire, [US, THEM, None], None)]
#[case::removal_of_a_database_of_another(Operation::Drop, [THEM, US, US], Some(0))]
#[case::removal_with_an_unmarked_writer(Operation::Drop, [US, None, US], Some(1))]
#[tokio::test]
async fn no_operation_changes_what_another_owner_or_nobody_marked(#[case] operation: Operation, #[case] owners: [Option<&str>; 3], #[case] refused: Option<usize>) -> Result<(), Box<dyn Error>> {
    const CATALOG: &str = "
        SELECT string_agg(jsonb_pretty(fact), E'\n' ORDER BY fact::text) FROM (
            SELECT to_jsonb(d) - '{datfrozenxid,datminmxid}'::text[] || jsonb_build_object('comment', shobj_description(oid, 'pg_database')) FROM pg_database d WHERE datname = $1
            UNION ALL SELECT to_jsonb(r) || jsonb_build_object('comment', shobj_description(oid, 'pg_authid')) FROM pg_authid r WHERE starts_with(rolname::text, $1)
            UNION ALL SELECT to_jsonb(s) FROM pg_db_role_setting s WHERE setdatabase = (SELECT oid FROM pg_database WHERE datname = $1)
        ) facts(fact)";
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let ours = Declared::new(&shared, "us", &password);
    let (name, writer, reader) = (&ours.name, &ours.roles.writer, &ours.roles.reader);
    shared.administer(format!("CREATE ROLE {writer} LOGIN; CREATE ROLE {reader} LOGIN")).await?;
    shared.administer(format!("CREATE DATABASE {name}")).await?;
    for (object, owner) in [format!("DATABASE {name}"), format!("ROLE {writer}"), format!("ROLE {reader}")].into_iter().zip(owners) {
        let comment = owner.map_or_else(|| "NULL".to_owned(), |owner| format!("'{}'", json!({ "owner": owner })));
        shared.administer(format!("COMMENT ON {object} IS {comment}")).await?;
    }
    let administrator = shared.connect("postgres");
    let catalog = async || sqlx::query_scalar::<_, Option<String>>(CATALOG).bind(name).fetch_one(&administrator).await;
    let before = catalog().await?;
    let subject = match operation.run(&ours).await {
        Ok(()) => None,
        Err(PostgresError::Refused { subject, .. }) => Some(subject),
        Err(PostgresError::Database(DatabaseRefusal { reason: Refusal::ForeignRole { role }, .. })) => Some(format!("role `{role}`")),
        Err(other) => return Err(other.into()),
    };
    let subjects = [format!("database `{name}`"), format!("role `{writer}`"), format!("role `{reader}`")];
    assert_eq!((subject.as_ref(), catalog().await?), (refused.and_then(|object| subjects.get(object)), before), "what is refused, and the server afterwards");
    shared.administer(format!("DROP DATABASE {name} WITH (FORCE)")).await?;
    Ok(shared.administer(format!("DROP ROLE {writer}, {reader}")).await?)
}

#[rstest]
#[case::membership("GRANT NEIGHBOR TO LOGIN", |neighbor: String| (vec![Excess::Membership { role: neighbor, grantor: "postgres".to_owned(), is_revocable: true }], Vec::new()))]
#[case::a_database("GRANT CONNECT ON DATABASE NEIGHBOR TO LOGIN", |neighbor: String| (Vec::new(), vec![neighbor]))]
#[case::a_table("CREATE TABLE note (); GRANT SELECT ON note TO LOGIN", |neighbor: String| (Vec::new(), vec![neighbor]))]
#[tokio::test]
async fn a_rotated_login_keeps_its_principal_and_loses_what_a_neighbor_gave_it(#[case] grant: &str, #[case] excess: fn(String) -> (Vec<Excess>, Vec<String>)) -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let [app, neighbor] = ["tests"; 2].map(|owner| Declared::new(&shared, owner, &password));
    for declared in [&app, &neighbor] {
        declared.reconcile(declared.spec()).await?;
    }
    let successor = format!("{}_next", app.name);
    let issued = IssuedLogin { user: &successor, principal: &app.roles.writer, password: &password, database: &app.name };
    app.server.follow(app.server.issue(&issued).await?).await?;
    let grant = grant.replace("NEIGHBOR", &neighbor.name).replace("LOGIN", &successor);
    sqlx::raw_sql(AssertSqlSafe(grant)).execute(&shared.connect(&neighbor.name)).await?;
    let state = async || {
        let observed = app.server.observe(&ServerSpec { issued: &[issued], .. }).await?;
        let role = observed.issued.get(&successor).and_then(Role::managed).cloned();
        Ok::<_, PostgresError>(role.map(|ManagedRole { login, excess, undeclared_databases, .. }| (login, excess, undeclared_databases)))
    };
    let before = state().await?;
    app.server.follow(app.server.issue(&issued).await?).await?;
    let after = state().await?;
    let entered = async |database: &str| permitted(login(shared.port, &successor, &password, database).await);
    let access = [entered(&app.name).await?, entered(&neighbor.name).await?];
    app.server.follow(app.server.remove_login(&successor).await?).await?;
    app.dropped().await?;
    neighbor.dropped().await?;
    assert_eq!(access, [true, false], "whether the login enters the database of its app and that of the neighbor");
    let (excess, undeclared_databases) = excess(neighbor.name);
    let expected = [(LoginState::Active, excess, undeclared_databases), (LoginState::Active, Vec::new(), Vec::new())];
    assert_eq!([before, after], expected.map(Some), "what the login has beyond its principal, before and after it is issued again");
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
    let issued = IssuedLogin { user: &successor, principal, password: &next, database: &app.name };
    app.server.follow(app.server.issue(&issued).await?).await?;
    let state = async |password: &SecretString| {
        let observed = app.server.observe(&ServerSpec { issued: &[IssuedLogin { password, ..issued }], .. }).await?;
        Ok::<_, PostgresError>(observed.issued.get(&successor).and_then(Role::managed).map(|role| role.login))
    };
    let active = state(&next).await?;
    let mismatch = state(&password).await?;
    shared.administer(format!("ALTER ROLE {successor} CONNECTION LIMIT 0")).await?;
    let blocked = state(&next).await?;
    app.server.follow(app.server.issue(&issued).await?).await?;
    login(shared.port, &successor, &next, &app.name).await?.close().await?;
    assert_eq!([blocked, state(&next).await?], [Some(LoginState::Disabled), Some(LoginState::Active)]);
    let recorded = [(app.name.clone(), app.roles.clone())];
    let observed = app.server.observe(&ServerSpec { recorded: &recorded, credentials: &BTreeMap::from([(principal.to_owned(), &next)]), .. }).await?;
    assert_eq!(observed.roles.get(principal).and_then(Role::managed).map(|role| role.login), Some(LoginState::PasswordMismatch));
    shared.administer(format!("REVOKE {principal} FROM {successor}")).await?;
    let revoked = state(&next).await?;
    shared.administer(format!("ALTER ROLE {successor} NOLOGIN")).await?;
    let disabled = state(&next).await?;
    let standby = permitted(login(shared.port, principal, &password, &app.name).await)?;
    app.server.follow(app.server.remove_login(&successor).await?).await?;
    let dropped = state(&next).await?;
    app.dropped().await?;
    assert_eq!([active, mismatch, revoked, disabled, dropped], [Some(LoginState::Active), Some(LoginState::PasswordMismatch), Some(LoginState::MembershipMismatch), Some(LoginState::Disabled), None]);
    assert!(standby);
    Ok(())
}

#[tokio::test]
async fn a_plan_names_what_a_login_lacks_until_it_has_the_rights_limits_and_settings_of_its_role() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let app = Declared::new(&shared, "tests", &password);
    let (writer, successor) = (&app.roles.writer, format!("{}_next", app.name));
    let databases = [app.spec()];
    let issued = [IssuedLogin { user: &successor, principal: writer, password: &password, database: &app.name }];
    let spec = ServerSpec { issued: &issued, ..app.server_spec(&databases) };
    settle(&app.server, &spec).await?;
    assert_eq!(left(&app.server, &spec).await?, None, "a login that was just made");
    let drifts = [
        (format!("ALTER ROLE {writer} SET work_mem = '7MB'"), vec![LoginChange::CopySettings]),
        (format!("REVOKE {writer} FROM {successor}"), vec![LoginChange::GrantPrincipal]),
        (format!("ALTER ROLE {successor} PASSWORD 'by hand'"), vec![LoginChange::Role(RoleChange::ResetLogin(&password))]),
        (format!("ALTER ROLE {successor} CREATEDB"), vec![LoginChange::Role(RoleChange::Revoke(Excess::Attribute(Attribute::CreateDb)))]),
    ];
    for (drift, expected) in drifts {
        shared.administer(drift.as_str()).await?;
        let plan = changes(&app.server, &spec).await?;
        assert_eq!(plan.logins.get(successor.as_str()).map(|login| &login.changes), Some(&expected), "after `{drift}`");
        settle(&app.server, &spec).await?;
        assert_eq!(left(&app.server, &spec).await?, None, "once `{drift}` is repaired");
    }
    shared.administer(format!("COMMENT ON ROLE {successor} IS NULL")).await?;
    let plan = app.server.plan(&spec, app.server.observe(&spec).await?).await;
    assert_eq!(plan.refused.into_keys().collect::<Vec<_>>(), [Subject::Database(app.name.clone())], "with a login that lost its mark");
    app.dropped().await?;
    Ok(shared.administer(format!("DROP ROLE {successor}")).await?)
}

#[tokio::test]
async fn a_login_stays_as_it_is_when_another_administrator_takes_over() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let [first, second] = [supplied_administrator(&shared).await?, supplied_administrator(&shared).await?];
    let app = Declared::new(&shared, "tests", &password).administered_by(&first);
    let (writer, reader, successor) = (&app.roles.writer, &app.roles.reader, format!("{}_next", app.name));
    let databases = [app.spec()];
    let issued = [IssuedLogin { user: &successor, principal: writer, password: &password, database: &app.name }];
    let spec = ServerSpec { issued: &issued, ..app.server_spec(&databases) };
    settle(&app.server, &spec).await?;
    shared.administer(format!("GRANT {writer}, {reader}, {successor} TO {second} WITH ADMIN OPTION; SET ROLE {first}; GRANT {reader} TO {successor}")).await?;
    let succeeding = app.clone().administered_by(&second);
    let observed = succeeding.server.observe(&spec).await?;
    let role = observed.issued.get(&successor).and_then(Role::managed).cloned().ok_or("the login is gone")?;
    let excess = Excess::Membership { role: reader.clone(), grantor: first.clone(), is_revocable: false };
    assert_eq!((role.login, role.excess), (LoginState::Active, vec![excess]), "the login, and a right only the former administrator can revoke");
    app.server.follow(app.server.remove_login(&successor).await?).await?;
    app.dropped().await?;
    Ok(shared.administer(format!("DROP OWNED BY {first}, {second}; DROP ROLE {first}, {second}")).await?)
}

#[tokio::test]
async fn poolers_learn_each_secret_and_are_asked_to_renew_changed_sessions_until_that_is_confirmed() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let app = Declared::new(&shared, "tests", &password);
    app.reconcile(app.spec()).await?;
    let (principal, successor) = (&app.roles.writer, format!("{}_next", app.name));
    let issued = IssuedLogin { user: &successor, principal, password: &password, database: &app.name };
    let renewed = async || app.server.issue(&issued).await.map(|changes| changes.databases);
    let first = renewed().await?;
    let session = login(shared.port, &successor, &password, &app.name).await?;
    shared.administer(format!("ALTER ROLE {principal} SET work_mem = '7MB'")).await?;
    let interrupted = renewed().await?;
    let changes = app.server.issue(&issued).await?;
    let repeated = changes.databases.clone();
    assert_eq!([first, interrupted, repeated], [BTreeSet::new(), [app.name.clone()].into(), [app.name.clone()].into()], "databases to renew after the creation, after a change, and once more");
    let secrets = app.server.login_secrets(&[&successor]).await?;
    assert_matches!(changes.logins.get(&successor), Some(PooledLogin::Admitted { principal: source, secret }) if source == principal && Some(secret.expose_secret()) == secrets.get(&successor).map(ExposeSecret::expose_secret));
    app.server.confirm_renewal(changes).await?;
    assert_eq!(renewed().await?, BTreeSet::new(), "databases to renew once the poolers have done it");
    session.close().await?;
    shared.administer(format!("ALTER ROLE {successor} PASSWORD 'by hand'")).await?;
    let repaired = app.server.issue(&issued).await?;
    assert_matches!(repaired.logins.get(&successor), Some(PooledLogin::Admitted { secret, .. }) if Some(secret.expose_secret()) == secrets.get(&successor).map(ExposeSecret::expose_secret));
    let retired = app.server.retire_login(principal, Some(&unique("standby").into())).await?;
    let secrets = app.server.login_secrets(&[principal]).await?;
    assert_matches!(retired.logins.get(principal), Some(PooledLogin::Disconnected { replacement: Some(secret) }) if Some(secret.expose_secret()) == secrets.get(principal).map(ExposeSecret::expose_secret));
    assert_matches!(app.server.remove_login(&successor).await?.logins.get(&successor), Some(PooledLogin::Removed));
    Ok(app.dropped().await?)
}

#[tokio::test]
async fn a_client_reaches_rows_alone_never_becomes_a_role_of_the_app_outlives_it_and_ends_at_once() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let app = Declared::new(&shared, "tests", &password);
    let (name, roles) = (&app.name, &app.roles);
    let RoleNames { writer, reader, editor, viewer, .. } = roles;
    app.reconcile(app.spec()).await?;
    let users @ [editing, reading] = &["editing", "reading"].map(|purpose| format!("{name}_{purpose}"));
    let issued = |user, principal| IssuedLogin { user, principal, password: &password, database: name };
    let clients = [Client { login: issued(editing, editor), reader: Some(issued(reading, viewer)), demand: Demand::default() }];
    let retaining = [DatabaseSpec { acquisition: Acquisition::Retain { schema: false }, ..app.spec() }];
    settle(&app.server, &ServerSpec { databases: &retaining, clients: &clients, credentials: &app.credentials, .. }).await?;
    let enter = async |role: &str| login(shared.port, role, &password, name).await;
    sqlx::raw_sql("CREATE TABLE note (id int PRIMARY KEY, body text); INSERT INTO note VALUES (1, 'first')").execute(&mut enter(writer).await?).await?;
    sqlx::raw_sql("CREATE SCHEMA observed; CREATE TABLE observed.job ()").execute(&shared.connect(name)).await?;
    let app_session = enter(reader).await?;
    let attempts = [
        ("SELECT FROM note".to_owned(), [true, true]),
        ("INSERT INTO note VALUES (2, 'second')".to_owned(), [true, false]),
        ("UPDATE note SET body = 'changed'".to_owned(), [true, false]),
        ("DELETE FROM note".to_owned(), [true, false]),
        ("TRUNCATE note".to_owned(), [false, false]),
        ("DROP TABLE note".to_owned(), [false, false]),
        ("CREATE TABLE other ()".to_owned(), [false, false]),
        ("SELECT FROM observed.job".to_owned(), [false, false]),
        (format!("SET ROLE {editor}"), [false, false]),
        (format!("SET ROLE {viewer}"), [false, false]),
        (format!("ALTER ROLE {reader} PASSWORD 'mine'"), [false, false]),
        (format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = '{reader}'"), [false, false]),
    ];
    for (statement, expected) in attempts {
        let attempted = users.each_ref().map(async |user| {
            let mut session = enter(user).await?;
            let mut transaction = session.begin_with("BEGIN READ WRITE").await?;
            let is_permitted = permitted(sqlx::raw_sql(AssertSqlSafe(statement.as_str())).execute(&mut *transaction).await)?;
            transaction.rollback().await?;
            session.close().await.map(|()| is_permitted)
        });
        let [edited, read] = attempted;
        assert_eq!([edited.await?, read.await?], expected, "whether each client may run `{statement}`");
    }
    app_session.close().await?;

    let recorded = [(name.clone(), roles.clone())];
    let retained = ServerSpec { recorded: &recorded, clients: &clients, credentials: &app.credentials, .. };
    settle(&app.server, &retained).await?;
    assert_eq!(sqlstate(enter(writer).await)?.as_deref(), Some("28P01"), "the login of an app that is gone");
    sqlx::raw_sql("UPDATE note SET body = 'edited'").execute(&mut enter(editing).await?).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_one(&mut enter(reading).await?).await?, "edited", "what a reader finds after the app is gone");
    let plan = app.server.plan(&retained, app.server.observe(&retained).await?).await;
    let settled = plan.logins.iter().map(|(user, login)| (*user, login.changes.as_slice())).collect::<Vec<_>>();
    assert_eq!(settled, users.each_ref().map(|user| (user.as_str(), &[][..])), "both logins, and what they lack");

    let mut holder = enter(reading).await?;
    sqlx::raw_sql("BEGIN READ WRITE; SELECT lo_from_bytea(7, 'a photo'); COMMIT; SET idle_in_transaction_session_timeout = 0; BEGIN; SELECT 1").execute(&mut holder).await?;
    for _ in ["at first", "again"] {
        app.server.follow(app.server.end_client(reading).await?).await?;
    }
    assert!(holder.ping().await.is_err(), "an open transaction keeps the session of a client that was ended");
    let left = "SELECT (SELECT pg_get_userbyid(lomowner)::text FROM pg_largeobject_metadata WHERE oid = 7), EXISTS (SELECT FROM pg_roles WHERE rolname = $1)";
    assert_eq!(sqlx::query_as::<_, (String, bool)>(left).bind(reading).fetch_one(&shared.connect(name)).await?, (writer.clone(), false), "who owns what the client made, and whether its role exists");
    app.server.drop_databases(&retained).await?;
    assert_eq!(remaining(&shared, &[&app]).await?, [""; 0], "after the drop of the database");
    Ok(())
}

#[tokio::test]
async fn an_administrator_who_is_no_superuser_manages_a_database_and_every_kind_of_login() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let administrator = supplied_administrator(&shared).await?;
    let app = Declared::new(&shared, "tests", &password).administered_by(&administrator);
    let (name, roles) = (&app.name, &app.roles);
    app.reconcile(app.spec()).await?;
    assert_eq!(app.left(app.spec()).await?, None, "a second plan");

    let [successor, guest] = ["successor", "guest"].map(|purpose| format!("{name}_{purpose}"));
    let rotated = IssuedLogin { user: &successor, principal: &roles.writer, password: &password, database: name };
    app.server.follow(app.server.issue(&rotated).await?).await?;
    let mut session = login(shared.port, &successor, &password, name).await?;
    sqlx::raw_sql("CREATE TABLE note (body text)").execute(&mut session).await?;
    let clients = [Client { login: IssuedLogin { user: &guest, principal: &roles.editor, ..rotated }, reader: None, demand: Demand::default() }];
    settle(&app.server, &ServerSpec { databases: &[app.spec()], issued: &[rotated], clients: &clients, credentials: &app.credentials, .. }).await?;
    let mut holder = login(shared.port, &guest, &password, name).await?;
    sqlx::raw_sql("INSERT INTO note VALUES ('of a guest'); BEGIN; SELECT FROM note").execute(&mut holder).await?;

    let recorded = [(name.clone(), roles.clone())];
    let retained = ServerSpec { recorded: &recorded, issued: &[rotated], clients: &clients, credentials: &app.credentials, .. };
    settle(&app.server, &retained).await?;
    assert!(session.ping().await.is_err(), "the session of a login that is gone");
    let mut admitted = Vec::new();
    for role in [&roles.writer, &roles.reader, &successor, &guest] {
        admitted.push(sqlstate(login(shared.port, role, &password, name).await)?.is_none());
    }
    assert_eq!(admitted, [false, false, false, true], "logins of the writer, the reader, the successor and the guest once the app is gone");
    app.server.follow(app.server.end_client(&guest).await?).await?;
    assert!(holder.ping().await.is_err(), "the session of a client that was ended");
    app.server.drop_databases(&retained).await?;
    assert_eq!(remaining(&shared, &[&app]).await?, [""; 0], "after the drop of the database");
    Ok(())
}

#[tokio::test]
async fn an_administrator_who_is_no_superuser_leaves_a_former_owner_nothing_another_role_gave_it() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let administrator = supplied_administrator(&shared).await?;
    let declared = Declared::new(&shared, "us", &password).administered_by(&administrator);
    let [former, other] = ["former", "other"].map(|purpose| unique(purpose).replace('-', "_"));
    shared.administer(format!("SET ROLE {administrator}; CREATE ROLE {former}; CREATE ROLE {other}")).await?;
    shared.administer(format!("CREATE DATABASE {} OWNER {former}", declared.name)).await?;
    let objects = format!(
        "CREATE TABLE note (); ALTER TABLE note OWNER TO {former}; CREATE TYPE mood AS ENUM ('good'); ALTER TYPE mood OWNER TO {other};
         SET ROLE {other}; GRANT USAGE ON TYPE mood TO {former}; RESET ROLE"
    );
    sqlx::raw_sql(AssertSqlSafe(objects)).execute(&shared.connect(&declared.name)).await?;
    declared.reconcile(DatabaseSpec { acquisition: Acquisition::Adopt, ..declared.spec() }).await?;
    shared.administer(format!("DROP ROLE {former}, {other}")).await?;
    Ok(declared.dropped().await?)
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
    let observed = app.server.observe(&retained).await?;
    let logins = [LoginSpec { role: &mover, direct_connections: 1, pooled_clients: BTreeMap::from([(app.name.as_str(), 1)]), .. }];
    let retained = ServerSpec { logins: &logins, ..retained };
    let plan = app.server.plan(&retained, observed).await;
    shared.administer(format!("DROP ROLE {mover}")).await?;
    app.dropped().await?;
    let refusal = plan.refused.get(&Subject::Database(app.name.clone()));
    assert_matches!(refusal, Some(PostgresError::Database(DatabaseRefusal { reason: Refusal::ForeignRole { role }, .. })) if *role == mover);
    assert!(!plan.roles.contains_key(mover.as_str()));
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
async fn an_adoption_takes_no_role_that_is_used_elsewhere() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let [declared, other] = ["us"; 2].map(|owner| Declared::new(&shared, owner, &password));
    let (name, writer, ledger) = (&declared.name, &declared.roles.writer, &other.name);
    shared.administer(format!("CREATE ROLE {writer} LOGIN SUPERUSER PASSWORD '{PASSWORD}'")).await?;
    for database in [name, ledger] {
        shared.administer(format!("CREATE DATABASE {database} OWNER {writer}")).await?;
    }
    let adopting = DatabaseSpec { acquisition: Acquisition::Adopt, ..declared.spec() };
    let uses = async || match declared.reconcile(adopting).await {
        Ok(()) => Ok(Vec::new()),
        Err(PostgresError::Database(DatabaseRefusal { reason: Refusal::SharedRole { role, uses }, .. })) if role == *writer => Ok(uses.into_iter().collect()),
        Err(other) => Err(other),
    };
    assert_eq!(uses().await?, [RoleUse::Superuser, RoleUse::Owner(ledger.clone())], "a superuser with another database");
    shared.administer(format!("ALTER ROLE {writer} NOSUPERUSER")).await?;
    assert_eq!(uses().await?, [RoleUse::Owner(ledger.clone())], "an owner of another database");
    login(shared.port, writer, &password, ledger).await?.close().await?;
    shared.administer(format!("ALTER DATABASE {ledger} OWNER TO CURRENT_USER")).await?;
    assert_eq!(uses().await?, [], "a role of the adopted database alone");
    shared.administer(format!("DROP DATABASE {ledger} WITH (FORCE)")).await?;
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_program_keeps_its_password_until_the_database_it_loses_is_taken_over() -> Result<(), Box<dyn Error>> {
    let (shared, password, by_hand) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD), SecretString::from("by hand"));
    let declared = Declared::new(&shared, "us", &password);
    let (name, writer) = (&declared.name, &declared.roles.writer);
    shared.administer(format!("CREATE ROLE {writer} LOGIN PASSWORD 'by hand'")).await?;
    shared.administer(format!("CREATE DATABASE {name} OWNER {writer}")).await?;
    let pool = shared.connect(name);
    sqlx::raw_sql(AssertSqlSafe(format!("SET ROLE {writer}; CREATE TABLE note (body text); RESET ROLE"))).execute(&pool).await?;
    let enters = async |password: &SecretString| Ok::<_, Box<dyn Error>>(sqlstate(login(shared.port, writer, password, name).await)?.is_none());
    let stands = async |cut: &str| {
        let is_taken = sqlx::query_scalar::<_, bool>("SELECT shobj_description(oid, 'pg_database') IS NOT NULL FROM pg_database WHERE datname = current_database()").fetch_one(&pool).await?;
        assert!(is_taken || enters(&by_hand).await?, "the program stands outside of a database that is still its own after {cut}");
        Ok::<_, Box<dyn Error>>(())
    };
    let adopting = DatabaseSpec { acquisition: Acquisition::Adopt, ..declared.spec() };
    cut_at_each_statement(&pool, async || declared.reconcile(adopting).await, &stands).await?;
    assert_eq!([enters(&by_hand).await?, enters(&password).await?], [false, true], "passwords that enter after the adoption");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_database_passes_whole_to_another_app_of_its_owner_wherever_the_adoption_is_cut() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let [former, next] = ["tests"; 2].map(|owner| Declared::new(&shared, owner, &password));
    let enter = async |role: &str| login(shared.port, role, &password, &former.name).await;
    former.reconcile(former.spec()).await?;
    sqlx::raw_sql("CREATE TABLE note (body text); INSERT INTO note VALUES ('kept')").execute(&mut enter(&former.roles.writer).await?).await?;
    let pool = shared.connect(&former.name);
    let adopting = DatabaseSpec { name: &former.name, acquisition: Acquisition::Adopt, ..next.spec() };
    cut_at_each_statement(&pool, async || next.reconcile(adopting).await, &async |_: &str| Ok(())).await?;
    let owner = "SELECT pg_get_userbyid(relowner)::text FROM pg_class WHERE relname = 'note'";
    assert_eq!(sqlx::query_scalar::<_, String>(owner).fetch_one(&pool).await?, next.roles.writer, "who owns the table of the former app");
    assert!(!permitted(enter(&former.roles.writer).await)?, "the former app still enters");
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_one(&mut enter(&next.roles.reader).await?).await?, "kept");
    assert_eq!(next.left(adopting).await?, None, "a second adoption");
    let recorded = [(former.name.clone(), next.roles.clone()), (next.name.clone(), former.roles.clone())];
    Ok(next.server.drop_databases(&ServerSpec { recorded: &recorded, .. }).await?)
}

#[tokio::test]
async fn an_adoption_keeps_everybody_with_rights_of_their_own_and_leaves_our_functions_alone() -> Result<(), Box<dyn Error>> {
    const FUNCTIONS: &str = "SELECT DISTINCT pg_get_userbyid(proowner)::text FROM pg_proc WHERE pronamespace = 'wal_positions'::regnamespace";
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let declared = Declared::new(&shared, "us", &password);
    let (name, [former, analyst, visitor]) = (&declared.name, ["former", "analyst", "visitor"].map(|purpose| unique(purpose).replace('-', "_")));
    shared.administer(format!("CREATE ROLE {former}; CREATE ROLE {analyst} LOGIN PASSWORD '{PASSWORD}'; CREATE ROLE {visitor} LOGIN PASSWORD '{PASSWORD}'")).await?;
    shared.administer(format!("CREATE DATABASE {name} OWNER {former}")).await?;
    let pool = shared.connect(name);
    let objects = format!(
        r#"SET ROLE {former}; CREATE SCHEMA "Sales"; CREATE TABLE "Sales".sale (day int); CREATE TABLE note (body text);
           GRANT USAGE ON SCHEMA "Sales" TO PUBLIC; GRANT SELECT ON "Sales".sale, note TO {analyst}; RESET ROLE"#
    );
    sqlx::raw_sql(AssertSqlSafe(objects)).execute(&pool).await?;
    declared.reconcile(DatabaseSpec { acquisition: Acquisition::Adopt, ..declared.spec() }).await?;
    let mut session = login(shared.port, &analyst, &password, name).await?;
    sqlx::raw_sql(r#"SELECT FROM "Sales".sale; SELECT FROM note"#).execute(&mut session).await?;
    session.close().await?;
    assert!(!permitted(login(shared.port, &visitor, &password, name).await)?, "somebody without a right of their own enters");
    assert_eq!(sqlx::query_scalar::<_, String>(FUNCTIONS).fetch_all(&pool).await?, ["postgres"], "who owns the functions of the library");
    pool.close().await;
    declared.dropped().await?;
    Ok(shared.administer(format!("DROP ROLE {former}, {analyst}, {visitor}")).await?)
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
async fn a_supplied_administrator_ends_all_logins_of_ours_that_are_not_valid_and_leaves_those_of_others() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let (administrator, owner) = (supplied_administrator(&shared).await?, unique("owner"));
    let app = Declared::new(&shared, &owner, &password).administered_by(&administrator);
    let (name, server, RoleNames { writer, reader, .. }) = (&app.name, &app.server, &app.roles);
    app.reconcile(app.spec()).await?;
    let [former, visitor] = ["former", "visitor"].map(|purpose| format!("{name}_{purpose}"));
    server.follow(server.issue(&IssuedLogin { user: &former, principal: writer, password: &password, database: name }).await?).await?;
    shared.administer(format!("CREATE ROLE {visitor} LOGIN PASSWORD '{PASSWORD}'")).await?;
    let mut open = login(shared.port, &former, &password, name).await?;
    sqlx::raw_sql("BEGIN; SELECT").execute(&mut open).await?;
    let admitted = async || {
        let mut admitted = Vec::new();
        for role in [writer, reader, &former, &visitor] {
            admitted.push(matches!(sqlstate(login(shared.port, role, &password, name).await)?.as_deref(), None | Some("42501")));
        }
        Ok::<_, sqlx::Error>(admitted)
    };

    let ended = server.end_other_logins(&[writer.as_str()].into()).await?;
    assert_eq!(ended, [reader, &former].map(ToOwned::to_owned).into(), "logins that nobody called valid");
    assert!(open.ping().await.is_err(), "an open transaction of a login that ended");
    assert_eq!(admitted().await?, [true, false, false, true], "logins of the writer, the reader, a former rotation and somebody else");
    let emptied = [server.end_other_logins(&BTreeSet::new()).await?, server.end_other_logins(&BTreeSet::new()).await?];
    assert_eq!((emptied, admitted().await?), ([[writer.clone()].into(), [].into()], vec![false, false, false, true]), "a server that no app uses any more, and a repeat");

    server.follow(server.remove_login(&former).await?).await?;
    app.dropped().await?;
    Ok(shared.administer(format!("DROP ROLE {visitor}")).await?)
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
    let issued = [IssuedLogin { user: "app_next", principal: "app", password: &password, database: "app" }];
    let spec = ServerSpec { databases: &databases, issued: &issued, credentials: &credentials, .. };
    settle(&server, &spec).await?;
    sqlx::raw_sql(DRIFT).execute(&mut enter("postgres", "app").await?).await?;
    let admitted = async || Ok::<_, sqlx::Error>([permitted(enter("app", "neighbor").await)?, permitted(enter("app_next", "neighbor").await)?]);
    let before = admitted().await?;
    settle(&server, &spec).await?;
    assert_eq!([before, admitted().await?], [[true; 2], [false; 2]], "whether an app and its issued login enter the database of a neighbor, before and after");
    assert_eq!(left(&server, &spec).await?, None, "the next plan, where a table was open to everyone");
    Ok(())
}

#[tokio::test]
async fn an_app_its_guest_and_a_sender_without_a_database_lose_a_role_given_by_hand() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (SharedServer::of_this_run()?, SecretString::from(PASSWORD));
    let [host, neighbor, guest] = ["tests"; 3].map(|owner| Declared::new(&shared, owner, &password));
    let sender = unique("sender").replace('-', "_");
    let credentials = guest.credentials.clone().into_iter().chain([(sender.clone(), &password)]).collect();
    let logins = [LoginSpec { role: &sender, direct_connections: 1, pooled_clients: BTreeMap::new(), .. }];
    let reading = [DatabaseSpec { name: &host.name, acquisition: Acquisition::Read, ..guest.spec() }];
    let spec = ServerSpec { databases: &reading, logins: &logins, credentials: &credentials, .. };
    let settle_apps = async || {
        host.reconcile(host.spec()).await?;
        settle(&guest.server, &spec).await
    };
    neighbor.reconcile(neighbor.spec()).await?;
    settle_apps().await?;
    let roles = [&host.roles.writer, &guest.roles.writer, &sender];
    let admitted = async || {
        let [owning, reading, sending] = roles.map(async |role| permitted(login(shared.port, role, &password, &neighbor.name).await));
        Ok::<_, sqlx::Error>([owning.await?, reading.await?, sending.await?])
    };
    shared.administer(format!("GRANT {} TO {}, {}, {sender}", neighbor.roles.writer, host.roles.writer, guest.roles.writer)).await?;
    let before = admitted().await?;
    settle_apps().await?;
    let after = admitted().await?;
    let retiring = ServerSpec { logins: &[], recorded_logins: &[&sender], ..spec };
    settle(&guest.server, &retiring).await?;
    let can_login = sqlx::query_scalar::<_, bool>("SELECT rolcanlogin FROM pg_catalog.pg_roles WHERE rolname = $1");
    assert!(!can_login.bind(&sender).fetch_one(&shared.connect("postgres")).await?);
    login(shared.port, &guest.roles.writer, &password, &host.name).await?.close().await?;
    shared.administer(format!("DROP ROLE {sender}")).await?;
    assert_eq!([before, after], [[true; 3], [false; 3]], "whether the app, its guest and the sender enter the database of a neighbor, before and after");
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
    let objects = format!(
        "ALTER TABLE note OWNER TO {writer}; ALTER DEFAULT PRIVILEGES FOR ROLE {writer} GRANT SELECT ON TABLES TO {reader};
         CREATE EXTENSION postgres_fdw; CREATE SERVER other FOREIGN DATA WRAPPER postgres_fdw; CREATE USER MAPPING FOR {writer} SERVER other"
    );
    sqlx::raw_sql(AssertSqlSafe(objects)).execute(&pool).await?;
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
    "RESET ROLE; CREATE EXTENSION postgres_fdw; CREATE SERVER other FOREIGN DATA WRAPPER postgres_fdw;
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
        Some([first, second]) => {
            let mut open = pool.begin().await?;
            sqlx::raw_sql(AssertSqlSafe(format!("SET LOCAL deadlock_timeout = '1h'; {first}"))).execute(&mut *open).await?;
            let writing = async {
                until(&pool, "EXISTS (SELECT FROM pg_locks JOIN pg_database d ON d.oid = database WHERE datname = current_database() AND NOT granted)").await?;
                sqlx::raw_sql(second).execute(&mut *open).await?;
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
    assert_eq!([declared.left(adopting).await?, declared.left(declared.spec()).await?], [None, None], "a second adoption, and the database as our own");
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
    let mappings = sqlx::query_as::<_, (String, Option<Vec<String>>)>(mappings).fetch_all(&pool).await?;
    let options = [None, Some(["user=a b", r"password=x='y\z"].map(str::to_owned).to_vec())];
    assert_eq!(mappings, options.map(|options| (declared.roles.writer.clone(), options)), "the mapping of the oddly named server, and the one with a password");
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
    let admissions = [admitted(&host.name).await?, admitted(&own).await?, admitted(&guest.name).await?];
    assert_eq!(admissions, [false, true, true], "the database the app read before, one it owns that no declaration names, and the one it was given");
    assert_eq!(guest.left(guest.spec()).await?, None, "the next plan");
    shared.administer(format!("DROP DATABASE {own} WITH (FORCE)")).await?;
    host.dropped().await?;
    Ok(guest.dropped().await?)
}
