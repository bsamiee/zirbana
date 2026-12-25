use core::error::Error;
use core::iter::{once, repeat_n};
use core::num::NonZero;
use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use rstest::rstest;
use secrecy::SecretString;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_faults::{Fault, sweep, wire};
use zirbana_placement::catalog::Generated;
use zirbana_postgres::databases::Acquisition;
use zirbana_postgres::schema::Declaration;
use zirbana_postgres::{DatabaseSpec, Endpoints, PostgresError, Server, ServerSpec};

use super::declared::Declared;
use super::server::{login, sqlstate, until};
use crate::support::services::{self, LocalServices};
use crate::support::shared::{self, Shared};
use crate::support::unique;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Create,
    Adopt,
    Read,
    Retire,
    Drop,
}

impl Operation {
    async fn run(self, declared: &Declared<'_>) -> Result<(), PostgresError> {
        let acquired = async |acquisition| declared.reconcile(DatabaseSpec { acquisition, ..declared.spec() }).await;
        match self {
            Self::Create => acquired(Acquisition::Create).await,
            Self::Adopt => acquired(Acquisition::Adopt).await,
            Self::Read => acquired(Acquisition::Read).await,
            Self::Retire => {
                let recorded = BTreeMap::from([(declared.name.clone(), declared.roles.clone())]);
                declared.server.reconcile(&ServerSpec { databases: &[], logins: &[], recorded: &recorded }, &declared.credentials).await.map(drop)
            }
            Self::Drop => declared.dropped().await,
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn is_refusal(failure: &PostgresError) -> bool {
    match failure {
        PostgresError::Independent(failures) => failures.iter().all(is_refusal),
        PostgresError::Refused { .. } => true,
        _ => false,
    }
}

fn permitted<T>(outcome: Result<T, sqlx::Error>) -> Result<bool, sqlx::Error> {
    match sqlstate(outcome)?.as_deref() {
        None => Ok(true),
        Some("42501") => Ok(false),
        Some(other) => Err(sqlx::Error::Protocol(format!("SQLSTATE {other} in place of an answer about privileges"))),
    }
}

async fn catalog(shared: &Shared, declared: &Declared<'_>) -> Result<String, Box<dyn Error>> {
    const FACTS: &str = "
        SELECT string_agg(jsonb_pretty(fact), E'\n' ORDER BY fact::text) FROM (
            SELECT to_jsonb(d) - '{datfrozenxid,datminmxid}'::text[] || jsonb_build_object('mark', shobj_description(oid, 'pg_database')) FROM pg_database d WHERE datname = $1
            UNION ALL SELECT to_jsonb(r) || jsonb_build_object('mark', shobj_description(oid, 'pg_authid')) FROM pg_authid r WHERE rolname = ANY($2)
            UNION ALL SELECT to_jsonb(s) FROM pg_db_role_setting s WHERE setdatabase = (SELECT oid FROM pg_database WHERE datname = $1)
        ) held(fact)";
    let names = declared.roles.iter().collect::<Vec<_>>();
    let facts = sqlx::query_scalar::<_, String>(FACTS).bind(&declared.name).bind(names).fetch_one(&shared.connected("postgres")).await?;
    Ok(format!("{facts}\n{}", shared.dump(&declared.name, "public").await?))
}

async fn remaining(shared: &Shared, declared: &Declared<'_>) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT name::text FROM (SELECT datname FROM pg_database UNION ALL SELECT rolname FROM pg_roles) held(name) WHERE starts_with(name::text, $1)")
        .bind(&declared.name)
        .fetch_all(&shared.connected("postgres"))
        .await
}

// --- [OWNERSHIP] -----------------------------------------------------------------------

const US: Option<&str> = Some("us");
const THEM: Option<&str> = Some("them");
const NOBODY: Option<&str> = None;

#[rstest]
#[case::all_of_it_theirs([THEM; 3], "ours", &[Operation::Create, Operation::Adopt, Operation::Read, Operation::Retire, Operation::Drop])]
#[case::theirs_with_a_password_we_hold_too([THEM; 3], shared::PASSWORD, &[Operation::Create, Operation::Adopt, Operation::Read, Operation::Retire, Operation::Drop])]
#[case::made_by_hand([NOBODY; 3], "ours", &[Operation::Create, Operation::Read, Operation::Retire, Operation::Drop])]
#[case::their_role_on_our_database([US, US, THEM], "ours", &[Operation::Create, Operation::Adopt, Operation::Read, Operation::Drop])]
#[case::a_role_made_by_hand_on_our_database([US, US, NOBODY], "ours", &[Operation::Create, Operation::Read, Operation::Drop])]
#[case::their_roles_on_a_database_made_by_hand([NOBODY, THEM, THEM], "ours", &[Operation::Create, Operation::Adopt, Operation::Read, Operation::Retire, Operation::Drop])]
#[case::their_database_under_our_roles([THEM, US, US], "ours", &[Operation::Create, Operation::Adopt, Operation::Drop])]
#[tokio::test]
async fn no_operation_changes_what_another_owner_or_nobody_marked(#[case] owners: [Option<&str>; 3], #[case] held_password: &str, #[case] operations: &[Operation]) -> Result<(), Box<dyn Error>> {
    let (shared, password, ours) = (shared::postgres().await?, SecretString::from(shared::PASSWORD), SecretString::from(held_password));
    let theirs = Declared::new(&shared, "them", &password);
    theirs.reconcile(theirs.spec()).await?;
    let (name, writer, reader) = (&theirs.name, &theirs.roles.writer, &theirs.roles.reader);
    sqlx::raw_sql("CREATE TABLE sale (total int)").execute(&mut login(shared.port, writer, &password, name).await?).await?;
    for (object, owner) in [format!("DATABASE {name}"), format!("ROLE {writer}"), format!("ROLE {reader}")].into_iter().zip(owners) {
        let mark = owner.map_or_else(|| "NULL".to_owned(), |holder| format!("'{}'", json!({ "owner": holder })));
        shared.administered(format!("COMMENT ON {object} IS {mark}")).await?;
    }
    let rival = Declared { server: shared.server("us", &password), credentials: theirs.roles.iter().map(|role| (role.to_owned(), &ours)).collect(), ..theirs.clone() };
    let before = catalog(&shared, &theirs).await?;
    for operation in operations {
        let is_accepted = match operation.run(&rival).await {
            Ok(()) => true,
            Err(failure) if is_refusal(&failure) => false,
            Err(other) => return Err(other.into()),
        };
        assert_eq!(is_accepted, *operation == Operation::Retire, "{operation:?} is refused, and a retirement passes over what is not ours");
        assert_eq!(catalog(&shared, &theirs).await.unwrap_or_else(|gone| gone.to_string()), before, "after {operation:?}");
    }
    shared.administered(format!("DROP DATABASE {name} WITH (FORCE)")).await?;
    Ok(shared.administered(format!("DROP ROLE {writer}, {reader}")).await?)
}

#[tokio::test]
async fn a_database_we_cannot_have_is_named_and_its_neighbor_is_made_usable() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let [taken, missing, sound] = ["them", "us", "us"].map(|owner| Declared::new(&shared, owner, &password));
    taken.reconcile(taken.spec()).await?;
    let databases = [taken.spec(), DatabaseSpec { acquisition: Acquisition::Adopt, ..missing.spec() }, sound.spec()];
    let credentials = missing.credentials.iter().chain(&sound.credentials).map(|(role, held)| (role.clone(), *held)).collect();
    let failed = sound.server.reconcile(&ServerSpec { databases: &databases, logins: &[], recorded: &BTreeMap::new() }, &credentials).await;
    let failure = failed.err().map_or_default(|failure| failure.to_string());
    assert_eq!([&taken, &missing, &sound].map(|declared| failure.contains(&declared.name)), [true, true, false], "databases named in `{failure}`");
    login(shared.port, &sound.roles.writer, &password, &sound.name).await?.close().await?;
    assert_eq!(remaining(&shared, &missing).await?, Vec::<String>::new(), "what a refused adoption made");
    sound.dropped().await?;
    Ok(taken.dropped().await?)
}

#[rstest]
#[case::relations_routines_and_types(
    "CREATE SCHEMA shop; CREATE TYPE shop.mood AS ENUM ('good'); CREATE DOMAIN shop.amount AS int CHECK (VALUE > 0); CREATE TYPE shop.parcel AS (weight int); CREATE SEQUENCE shop.ticket;
     CREATE TABLE shop.sale (id bigint GENERATED ALWAYS AS IDENTITY, day int NOT NULL, total shop.amount) PARTITION BY RANGE (day); CREATE TABLE shop.sale_1 PARTITION OF shop.sale DEFAULT;
     CREATE VIEW shop.recent AS SELECT * FROM shop.sale; CREATE MATERIALIZED VIEW shop.daily AS SELECT * FROM shop.sale;
     CREATE FUNCTION shop.one() RETURNS int LANGUAGE sql RETURN 1; CREATE PROCEDURE shop.clear() LANGUAGE sql AS 'DELETE FROM shop.sale';
     CREATE AGGREGATE shop.summed(int) (SFUNC = int4pl, STYPE = int)"
)]
#[case::large_objects_statistics_and_collations(
    "SELECT lo_from_bytea(0, 'a photo'); CREATE TABLE sale (day int, total int); CREATE STATISTICS spread ON day, total FROM sale; CREATE COLLATION house FROM \"C\""
)]
#[tokio::test]
async fn an_adopted_database_leaves_its_former_owner_nothing_and_its_logins_the_recorded_password(#[case] objects: &str) -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let (declared, former) = (Declared::new(&shared, "us", &password), unique("former").replace('-', "_"));
    let (name, writer) = (&declared.name, &declared.roles.writer);
    shared.administered(format!("CREATE ROLE {former}; CREATE ROLE {writer} LOGIN PASSWORD 'by hand'")).await?;
    shared.administered(format!("CREATE DATABASE {name} OWNER {former}")).await?;
    let pool = shared.connected(name);
    sqlx::raw_sql(AssertSqlSafe(format!("SET ROLE {former}; {objects}; RESET ROLE"))).execute(&pool).await?;
    let left = async || {
        let naming = "SELECT pg_describe_object(classid, objid, objsubid) FROM pg_shdepend WHERE refobjid = to_regrole($1) AND dbid = (SELECT oid FROM pg_database WHERE datname = current_database())";
        sqlx::query_scalar::<_, String>(naming).bind(&former).fetch_all(&pool).await
    };
    assert_ne!(left().await?, Vec::<String>::new(), "objects before the adoption");
    let adopted = || DatabaseSpec { acquisition: Acquisition::Adopt, ..declared.spec() };
    declared.reconcile(adopted()).await?;
    assert_eq!(left().await?, Vec::<String>::new(), "objects the former owner still holds");
    let by_hand = login(shared.port, writer, &SecretString::from("by hand"), name).await;
    assert_eq!(sqlstate(by_hand)?.as_deref(), Some("28P01"), "the login with its former password");
    login(shared.port, writer, &password, name).await?.close().await?;
    assert_eq!([declared.plan(adopted()).await?.changes, declared.plan(declared.spec()).await?.changes], [[], []], "a second adoption, and the database as our own");
    declared.dropped().await?;
    Ok(shared.administered(format!("DROP ROLE {former}")).await?)
}

#[tokio::test]
async fn a_database_we_read_opens_its_tables_to_our_app_and_stays_as_its_owner_declared_it() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let [theirs, ours] = ["them", "us"].map(|owner| Declared::new(&shared, owner, &password));
    theirs.reconcile(theirs.spec()).await?;
    let mut app = login(shared.port, &theirs.roles.writer, &password, &theirs.name).await?;
    sqlx::raw_sql("CREATE TABLE sale (total int); INSERT INTO sale VALUES (19)").execute(&mut app).await?;
    let guest = || DatabaseSpec { name: &theirs.name, acquisition: Acquisition::Read, ..ours.spec() };
    ours.reconcile(guest()).await?;
    let mut writer = login(shared.port, &ours.roles.writer, &password, &theirs.name).await?;
    sqlx::raw_sql("INSERT INTO sale VALUES (23)").execute(&mut writer).await?;
    let owned = permitted(sqlx::raw_sql("DROP TABLE sale").execute(&mut writer).await)?;
    let mut reader = login(shared.port, &ours.roles.reader, &password, &theirs.name).await?;
    let totals = sqlx::query_scalar::<_, i32>("SELECT total FROM sale ORDER BY 1").fetch_all(&mut reader).await?;
    assert_eq!((owned, totals), (false, vec![19, 23]));
    assert_eq!([theirs.plan(theirs.spec()).await?.changes, ours.plan(guest()).await?.changes], [[], []], "the next plan of its owner, and ours");
    theirs.dropped().await?;
    ours.dropped().await?;
    assert_eq!([remaining(&shared, &theirs).await?, remaining(&shared, &ours).await?], [const { Vec::<String>::new() }; 2], "databases and roles of both");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_database_cut_off_at_any_answer_is_finished_by_its_repeat_and_gone_after_a_drop(#[values(true, false)] is_wanted: bool) -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let swept = sweep(Fault::KilledAfter, 12, async |line| {
        let declared = Declared::new(&shared, "tests", &password);
        let (port, _proxy) = wire::postgres(format!("127.0.0.1:{}", shared.port), line).await?;
        let endpoints = Endpoints { server: NonZero::new(port).ok_or("the proxy has no port")?, ..declared.server.endpoints };
        let through = Declared { server: Server { endpoints, ..declared.server }, ..declared.clone() };
        let cut = line.until_killed(async {
            through.reconcile(through.spec()).await?;
            through.dropped().await
        });
        Box::pin(cut).await.transpose()?;
        let unfinished = format!("SELECT FROM pg_stat_activity WHERE state = 'active' AND pid <> pg_backend_pid() AND (datname = '{0}' OR strpos(query, '{0}') > 0)", declared.name);
        until(&shared.connected("postgres"), format!("NOT EXISTS ({unfinished})")).await?;
        if is_wanted {
            declared.reconcile(declared.spec()).await?;
            login(shared.port, &declared.roles.writer, &password, &declared.name).await?.close().await?;
            assert_eq!(declared.plan(declared.spec()).await?.changes, [], "after the repeat, {line}");
        }
        declared.dropped().await?;
        assert_eq!(remaining(&shared, &declared).await?, Vec::<String>::new(), "after the drop, {line}");
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(())
}

// --- [PRIVILEGES] ----------------------------------------------------------------------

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

const READING: [&str; 6] = ["SELECT FROM note", "SELECT FROM digest", "SELECT FROM archive.note", "SELECT last_value FROM ticket", "SELECT doubled(2)", "SELECT '[1]'::vector <-> '[2]'::vector"];

const WRITING: [&str; 8] = [
    "INSERT INTO note (body) VALUES ('new')",
    "UPDATE note SET body = 'changed'",
    "DELETE FROM note",
    "REFRESH MATERIALIZED VIEW digest",
    "SELECT nextval('ticket')",
    "SELECT emptied()",
    "SELECT elevated()",
    "CREATE TEMPORARY TABLE scratch ()",
];

const OWNING: [&str; 6] = [
    "TRUNCATE note",
    "SELECT setval('ticket', 7)",
    "CREATE TABLE mine ()",
    "CREATE SCHEMA mine",
    "CREATE ROLE newcomer",
    "SELECT set_config('role', pg_get_userbyid(datdba), true) FROM pg_database WHERE datname = current_database()",
];

async fn allowed(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> Result<BTreeSet<&'static str>, sqlx::Error> {
    let opened = login(port, role, password, database).await;
    let Ok(mut session) = opened else { return permitted(opened).map(|_| BTreeSet::new()) };
    let mut held = BTreeSet::new();
    for statement in READING.into_iter().chain(WRITING).chain(OWNING) {
        let mut undone = session.begin_with("BEGIN READ WRITE").await?;
        let is_permitted = permitted(sqlx::raw_sql(statement).execute(&mut *undone).await)?;
        undone.rollback().await?;
        held.extend(is_permitted.then_some(statement));
    }
    session.close().await?;
    Ok(held)
}

#[tokio::test]
async fn each_login_does_what_its_role_states_and_no_more_whatever_was_granted_or_revoked_by_hand() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared { extensions: BTreeMap::from([("vector".to_owned(), None)]), ..Declared::new(&shared, "tests", &password) };
    let stranger = Declared::new(&shared, "tests", &password);
    let (files, hazards) = (BTreeMap::from([(PathBuf::from("schema.sql"), OBJECTS.as_bytes().to_vec())]), BTreeSet::new());
    let spec = || DatabaseSpec { schema: Some(Declaration { files: &files, allowed_hazards: &hazards, .. }), ..declared.spec() };
    stranger.reconcile(stranger.spec()).await?;
    declared.reconcile(declared.spec()).await?;
    declared.reconcile(spec()).await?;

    let (name, writer, reader, owner) = (&declared.name, &declared.roles.writer, &declared.roles.reader, &declared.roles.owner);
    let logins = async || {
        let of = async |role: &str| allowed(shared.port, role, &password, name).await;
        Ok::<_, sqlx::Error>([of(writer).await?, of(reader).await?, of(&stranger.roles.writer).await?])
    };
    let wanted = [READING.into_iter().chain(WRITING).collect(), BTreeSet::from(READING), BTreeSet::new()];
    assert_eq!(logins().await?, wanted, "what the writer, the reader and another app may do");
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
    let pool = shared.connected(name);
    let everything = READING.into_iter().chain(WRITING).chain(OWNING).collect::<BTreeSet<_>>();
    for (drift, reached) in [(widened, everything), (narrowed, BTreeSet::new())] {
        sqlx::raw_sql(AssertSqlSafe(drift.as_str())).execute(&pool).await?;
        let [written, read, visited] = logins().await?;
        assert_eq!((&written, &read, visited.is_empty()), (&reached, &reached, reached.is_empty()), "what each login may do after `{drift}`");
        declared.reconcile(spec()).await?;
        assert_eq!(logins().await?, wanted, "what each login may do once `{drift}` is repaired");
        assert_eq!(declared.plan(spec()).await?.changes, [], "a third reconcile");
    }
    let mut session = login(shared.port, reader, &password, name).await?;
    let bounds = sqlx::query_as::<_, (String, bool)>("SELECT current_setting('default_transaction_read_only'), current_setting('temp_file_limit') <> '-1'").fetch_one(&mut session).await?;
    assert_eq!(bounds, ("on".to_owned(), true), "a reader starts read-only and cannot fill the disk");
    declared.dropped().await?;
    Ok(stranger.dropped().await?)
}

#[tokio::test]
async fn a_table_the_app_creates_itself_is_open_to_its_reader_at_once() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    let (name, writer, reader) = (&declared.name, &declared.roles.writer, &declared.roles.reader);
    declared.reconcile(declared.spec()).await?;
    let drift = format!("ALTER DEFAULT PRIVILEGES FOR ROLE {writer} REVOKE SELECT ON TABLES FROM {reader}; ALTER DEFAULT PRIVILEGES FOR ROLE {writer} GRANT INSERT ON TABLES TO PUBLIC");
    sqlx::raw_sql(AssertSqlSafe(drift)).execute(&shared.connected(name)).await?;
    declared.reconcile(declared.spec()).await?;
    let mut app = login(shared.port, writer, &password, name).await?;
    sqlx::raw_sql("CREATE TABLE visit (page text); INSERT INTO visit VALUES ('home')").execute(&mut app).await?;
    let mut session = login(shared.port, reader, &password, name).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT page FROM visit").fetch_all(&mut session).await?, ["home"]);
    let is_writable = permitted(sqlx::raw_sql("BEGIN READ WRITE; INSERT INTO visit VALUES ('cart'); COMMIT").execute(&mut session).await)?;
    assert!(!is_writable, "a reader writes to a table of its app");
    assert_eq!(declared.plan(declared.spec()).await?.changes, [], "the plan after the app created a table");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn an_app_given_the_role_of_another_app_by_hand_loses_it_at_its_next_reconcile() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let [host, guest] = ["tests"; 2].map(|owner| Declared::new(&shared, owner, &password));
    for declared in [&host, &guest] {
        declared.reconcile(declared.spec()).await?;
    }
    let is_admitted = async || permitted(login(shared.port, &guest.roles.writer, &password, &host.name).await);
    shared.administered(format!("GRANT {} TO {}", host.roles.writer, guest.roles.writer)).await?;
    let before = is_admitted().await?;
    guest.reconcile(guest.spec()).await?;
    assert_eq!([before, is_admitted().await?], [true, false], "an app enters the database of its neighbor, before and after");
    host.dropped().await?;
    Ok(guest.dropped().await?)
}

// --- [LOGINS] --------------------------------------------------------------------------

#[rstest]
#[case::another_password("PASSWORD 'by hand'")]
#[case::an_expired_password("VALID UNTIL '2001-01-01'")]
#[case::no_login("NOLOGIN")]
#[tokio::test]
async fn a_login_changed_by_hand_takes_its_recorded_password_again(#[case] change: &str) -> Result<(), Box<dyn Error>> {
    let (shared, password, by_hand) = (shared::postgres().await?, SecretString::from(shared::PASSWORD), SecretString::from("by hand"));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(declared.spec()).await?;
    let entered = async |secret: &SecretString| sqlstate(login(shared.port, &declared.roles.writer, secret, &declared.name).await);
    shared.administered(format!("ALTER ROLE {} {change}", declared.roles.writer)).await?;
    assert_ne!(entered(&password).await?, None, "the recorded password after `{change}`");
    declared.reconcile(declared.spec()).await?;
    assert_eq!([entered(&password).await?, entered(&by_hand).await?], [None, Some("28P01".to_owned())], "the recorded password and the other one");
    assert_eq!(declared.plan(declared.spec()).await?.changes, [], "the next plan");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_login_with_every_connection_in_use_is_left_as_it_is() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(declared.spec()).await?;
    let enter = async || login(shared.port, &declared.roles.reader, &password, &declared.name).await;
    let limit = sqlx::query_scalar::<_, i32>("SELECT rolconnlimit FROM pg_roles WHERE rolname = $1").bind(&declared.roles.reader).fetch_one(&shared.connected("postgres")).await?;
    let mut sessions = Vec::new();
    for _ in 0..limit {
        sessions.push(enter().await?);
    }
    assert_eq!(sqlstate(enter().await)?.as_deref(), Some("53300"), "one session past the {limit} of a reader");
    assert_eq!(declared.plan(declared.spec()).await?.changes, [], "the plan beside {} open sessions", sessions.len());
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_retirement_cut_before_it_ended_the_sessions_ends_them_when_repeated() -> Result<(), Box<dyn Error>> {
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(declared.spec()).await?;
    let mut app = login(shared.port, &declared.roles.writer, &password, &declared.name).await?;
    shared.administered(format!("ALTER ROLE {} NOLOGIN PASSWORD NULL", declared.roles.writer)).await?;
    let mut is_served = [true; 2];
    for served in &mut is_served {
        *served = sqlx::raw_sql("SELECT 1").execute(&mut app).await.is_ok();
        Operation::Retire.run(&declared).await?;
    }
    assert_eq!(is_served, [true, false], "a session of the login, before and after the retirement");
    Ok(declared.dropped().await?)
}

#[tokio::test]
async fn a_retired_app_loses_its_sessions_and_keeps_its_rows_while_its_neighbor_has_its_whole_budget() -> Result<(), Box<dyn Error>> {
    const PORTFOLIO: &str = "portfolio_db";
    const SHOP: &str = "shop_db";
    let case = LocalServices::new("host-retired").await?;
    let applied = async |apps: &[&str]| {
        let resources = apps.iter().map(|app| (*app, json!({"db": {"postgres": {}}}))).collect::<Value>();
        case.apply(resources, services::shared(ResourceKind::Postgres, &[])).await
    };
    applied(&["portfolio", "shop"]).await?;
    let record = case.stored(ServiceKind::RelationalDatabase).await?;
    let address = services::endpoints(&record)?;
    let (direct, pooled) = (address.server, address.pooler.ok_or("no pooler port")?);
    let [portfolio, shop] = [services::credential(&record, PORTFOLIO, Generated::Password)?, services::credential(&record, SHOP, Generated::Password)?];
    let served = async |[one, two]: &mut [PgConnection; 2]| [sqlx::raw_sql("SELECT 1").execute(one).await.is_ok(), sqlx::raw_sql("SELECT 1").execute(two).await.is_ok()];

    let mut leaving = [login(pooled, PORTFOLIO, portfolio, PORTFOLIO).await?, login(direct, PORTFOLIO, portfolio, PORTFOLIO).await?];
    let mut staying = [login(pooled, SHOP, shop, SHOP).await?, login(direct, SHOP, shop, SHOP).await?];
    sqlx::raw_sql("CREATE TABLE visit AS SELECT 'home' AS page").execute(&mut login(pooled, PORTFOLIO, portfolio, PORTFOLIO).await?).await?;
    let mut administrator = login(direct, "postgres", address.password, "postgres").await?;
    let limit = sqlx::query_scalar::<_, i32>("SELECT rolconnlimit FROM pg_roles WHERE rolname = $1").bind(SHOP).fetch_one(&mut administrator).await?;
    let mut busy = Vec::new();
    for port in repeat_n(pooled, usize::try_from(limit - 2)?).chain(once(direct)) {
        let mut session = login(port, SHOP, shop, SHOP).await?;
        sqlx::raw_sql("BEGIN").execute(&mut session).await?;
        busy.push(session);
    }
    assert_eq!(sqlstate(login(direct, SHOP, shop, SHOP).await)?.as_deref(), Some("53300"), "one session past the {limit} of the shop, two of them direct");
    for session in busy {
        session.close().await?;
    }

    applied(&["shop"]).await?;
    assert_eq!([served(&mut leaving).await, served(&mut staying).await], [[false; 2], [true; 2]], "pooled and direct sessions of the retired app and of its neighbor");
    let refused = [sqlstate(login(pooled, PORTFOLIO, portfolio, PORTFOLIO).await)?, sqlstate(login(direct, PORTFOLIO, portfolio, PORTFOLIO).await)?];
    assert_eq!(refused, [Some("08P01".to_owned()), Some("28P01".to_owned())], "new sessions of the retired app");
    applied(&["portfolio", "shop"]).await?;
    let mut returned = login(pooled, PORTFOLIO, portfolio, PORTFOLIO).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT page FROM visit").fetch_all(&mut returned).await?, ["home"], "rows after the return");
    Ok(())
}

// --- [MAINTENANCE] ---------------------------------------------------------------------

#[tokio::test]
async fn text_sorted_by_an_older_locale_is_found_again_after_a_refresh_that_was_cut_and_repeated() -> Result<(), Box<dyn Error>> {
    const ITEMS: &str = "
        CREATE COLLATION house (provider = icu, locale = 'und');
        CREATE TABLE item (id int PRIMARY KEY, name text COLLATE house, label text, code text COLLATE house, CONSTRAINT item_code EXCLUDE USING btree (code WITH =));
        CREATE INDEX item_name ON item (name);
        CREATE INDEX item_label ON item (label);
        INSERT INTO item SELECT n, 'item' || n, 'label' || n, 'code' || n FROM generate_series(1, 2000) n;";
    const UPGRADED: &str = "
        UPDATE pg_collation SET colllocale = 'und-u-kn-true', collversion = '1' WHERE collname = 'house';
        UPDATE pg_database SET datcollversion = '1' WHERE datname = current_database();";
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(declared.spec()).await?;
    let entered = async || login(shared.port, &declared.roles.writer, &password, &declared.name).await;
    let found = async || {
        let mut app = entered().await?;
        sqlx::raw_sql("SET enable_seqscan = off").execute(&mut app).await?;
        sqlx::query_scalar::<_, i64>("SELECT sum((SELECT count(*) FROM item WHERE name = 'item' || n))::bigint FROM generate_series(1, 2000) n").fetch_one(&mut app).await
    };
    sqlx::raw_sql(ITEMS).execute(&mut entered().await?).await?;
    let pool = shared.connected(&declared.name);
    let indexes = async || {
        let files = "SELECT relname::text, pg_relation_filenode(oid)::bigint FROM pg_class WHERE relkind = 'i' AND relnamespace = 'public'::regnamespace";
        sqlx::query_as::<_, (String, i64)>(files).fetch_all(&pool).await.map(BTreeMap::from_iter)
    };
    let before = indexes().await?;
    sqlx::raw_sql(UPGRADED).execute(&pool).await?;
    let stale = found().await?;
    assert!(stale < 2_000, "the older order still finds {stale} of 2000 rows");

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
    assert_ne!(indexes().await?.into_keys().collect::<Vec<_>>(), before.keys().cloned().collect::<Vec<_>>(), "indexes the cut left");
    declared.reconcile(declared.spec()).await?;
    let after = indexes().await?;
    let kept = before.iter().filter(|(index, file)| after.get(*index) == Some(*file)).map(|(index, _)| index.as_str()).collect::<Vec<_>>();
    assert_eq!((after.keys().collect::<Vec<_>>(), kept), (before.keys().collect::<Vec<_>>(), vec!["item_pkey"]), "every index is there once, and those over text are new");
    assert_eq!(found().await?, 2_000, "rows found through the index");
    assert_eq!(declared.plan(declared.spec()).await?.changes, [], "the next plan");
    Ok(declared.dropped().await?)
}

#[rstest]
#[tokio::test]
async fn rows_written_while_a_table_is_repacked_are_kept(#[values(None, Some("visit_pkey"))] index: Option<&str>) -> Result<(), Box<dyn Error>> {
    const GATED: &str = "
        SET tests.passes = 'on';
        CREATE TABLE visit (id int PRIMARY KEY, page text);
        CREATE FUNCTION gated(n int) RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$ BEGIN
            IF current_setting('tests.passes', true) IS NULL THEN PERFORM pg_advisory_xact_lock_shared(1); END IF;
            RETURN n;
        END $$;
        CREATE INDEX visit_gated ON visit (gated(id));
        INSERT INTO visit VALUES (3, 'cart'), (2, 'shop'), (1, 'home');";
    let (shared, password) = (shared::postgres().await?, SecretString::from(shared::PASSWORD));
    let declared = Declared::new(&shared, "tests", &password);
    declared.reconcile(declared.spec()).await?;
    let mut app = login(shared.port, &declared.roles.writer, &password, &declared.name).await?;
    sqlx::raw_sql(GATED).execute(&mut app).await?;
    let pool = shared.connected(&declared.name);
    let mut gate = pool.acquire().await?;
    sqlx::raw_sql("SELECT pg_advisory_lock(1)").execute(&mut *gate).await?;
    let mut repacking = pin!(declared.server.repack(&declared.name, "visit", index));
    let writing = async {
        until(&pool, "EXISTS (SELECT FROM pg_locks JOIN pg_database ON oid = database WHERE locktype = 'advisory' AND NOT granted AND datname = current_database())").await?;
        sqlx::raw_sql("INSERT INTO visit VALUES (4, 'bill'); UPDATE visit SET page = 'sale' WHERE id = 2; DELETE FROM visit WHERE id = 3").execute(&mut app).await?;
        sqlx::raw_sql("SELECT pg_advisory_unlock(1)").execute(&mut *gate).await?;
        Ok::<_, Box<dyn Error>>(())
    };
    tokio::select! {
        early = &mut repacking => return Err(format!("{early:?} before its table was copied").into()),
        written = writing => written?,
    }
    repacking.await?;
    let rows = sqlx::query_as::<_, (i32, String)>("SELECT id, page FROM visit ORDER BY id").fetch_all(&pool).await?;
    assert_eq!(rows, [(1, "home"), (2, "sale"), (4, "bill")].map(|(id, page)| (id, page.to_owned())));
    Ok(declared.dropped().await?)
}
