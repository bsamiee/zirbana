use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::FutureExt;
use futures::future::LocalBoxFuture;
use rstest::rstest;
use secrecy::SecretString;
use serde_json::json;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use zirbana_faults::{Failpoint, Fault, sweep, wire};
use zirbana_postgres::databases::{Acquisition, Contents, Refusal, Subject};
use zirbana_postgres::installation::{ADMINISTRATOR, RoleNames};
use zirbana_postgres::roles::{Client, ClientLogin, IssuedLogin, Login, LoginSpec, OpenTransactions, Principal, RoleUse, Service, ServiceLogin, ValidLogins};
use zirbana_postgres::schema::Desired;
use zirbana_postgres::{Demand, PostgresError, Server, ServerSpec};
use zirbana_postgres_tests::{OwnServer, PASSWORD, SharedServer, both, login, sqlstate, until};

use super::{Administrator, App, Folder, left, planned};

// --- [VALUES] --------------------------------------------------------------------------

const ACTIONS: [&str; 3] = [
    "SELECT FROM note; SELECT FROM digest; SELECT FROM archive.note; SELECT last_value FROM ticket; SELECT doubled(2); SELECT '[1]'::vector <-> '[2]'::vector",
    "INSERT INTO note (body) VALUES ('new'); UPDATE note SET body = 'changed'; DELETE FROM note; REFRESH MATERIALIZED VIEW digest; \
     SELECT nextval('ticket'); SELECT emptied(); SELECT elevated(); CREATE TEMPORARY TABLE scratch ()",
    "TRUNCATE note; SELECT setval('ticket', 7); CREATE TABLE mine (); CREATE SCHEMA mine; CREATE ROLE newcomer; SELECT FROM observed.job; \
     SELECT set_config('role', pg_get_userbyid(datdba), true) FROM pg_database WHERE datname = current_database(); \
     SELECT set_config('role', current_database() || '_write', true); SELECT set_config('role', current_database() || '_view', true)",
];

const EVERY_KIND: &str = r#"
CREATE SCHEMA shop; CREATE TYPE shop.mood AS ENUM ('good'); CREATE DOMAIN shop.amount AS int CHECK (VALUE > 0); CREATE TYPE shop.parcel AS (weight int); CREATE SEQUENCE shop.ticket;
CREATE TABLE shop.sale (id bigint GENERATED ALWAYS AS IDENTITY, day int NOT NULL, total shop.amount) PARTITION BY RANGE (day); CREATE TABLE shop.sale_1 PARTITION OF shop.sale DEFAULT;
CREATE VIEW shop.recent AS SELECT * FROM shop.sale; CREATE MATERIALIZED VIEW shop.daily AS SELECT * FROM shop.sale;
CREATE FUNCTION shop.one() RETURNS int LANGUAGE sql RETURN 1; CREATE PROCEDURE shop.clear() LANGUAGE sql AS 'DELETE FROM shop.sale'; CREATE AGGREGATE shop.summed(int) (SFUNC = int4pl, STYPE = int);
SELECT lo_from_bytea(0, 'a photo'); CREATE TABLE sale (day int, total int); CREATE STATISTICS spread ON day, total FROM sale; CREATE COLLATION house FROM "C";
CREATE TEXT SEARCH DICTIONARY plain (TEMPLATE = simple); CREATE TEXT SEARCH CONFIGURATION plain (COPY = simple); CREATE CONVERSION latin FOR 'LATIN1' TO 'UTF8' FROM iso8859_1_to_utf8;
CREATE FUNCTION near(int, int) RETURNS boolean IMMUTABLE LANGUAGE sql RETURN abs($1 - $2) < 2; CREATE OPERATOR ~~~ (LEFTARG = int, RIGHTARG = int, FUNCTION = near);
CREATE POLICY mine ON sale TO CURRENT_USER USING (true); CREATE PUBLICATION sales FOR TABLE sale;
CREATE TYPE mood AS ENUM ('good'); REVOKE ALL ON TYPE mood FROM PUBLIC; GRANT USAGE ON TYPE mood TO CURRENT_USER; REVOKE USAGE ON LANGUAGE sql FROM PUBLIC;
RESET ROLE; CREATE EXTENSION postgres_fdw; CREATE SERVER other FOREIGN DATA WRAPPER postgres_fdw; CREATE SERVER "it's $do$" FOREIGN DATA WRAPPER postgres_fdw;
GRANT USAGE ON FOREIGN SERVER other TO FORMER; GRANT USAGE ON FOREIGN DATA WRAPPER postgres_fdw TO FORMER; GRANT EXECUTE ON FUNCTION postgres_fdw_handler(), pg_ls_waldir() TO FORMER;
CREATE TYPE season AS ENUM ('winter'); GRANT USAGE ON TYPE season TO FORMER; SELECT lo_from_bytea(7, 'a photo'); GRANT SELECT ON LARGE OBJECT 7 TO FORMER;
CREATE USER MAPPING FOR FORMER SERVER other OPTIONS (user 'a b', password E'x=\'y\\z'); CREATE USER MAPPING FOR FORMER SERVER "it's $do$""#;

const GIVEN_BY_ANOTHER: &str = "SET ROLE administrator_of_SHOP; CREATE ROLE other_of_SHOP; RESET ROLE; CREATE TYPE mood AS ENUM ('good'); ALTER TYPE mood OWNER TO other_of_SHOP;
SET ROLE other_of_SHOP; GRANT USAGE ON TYPE mood TO FORMER";

const SHARED: &str = r#"CREATE SCHEMA "Sales"; CREATE TABLE "Sales".sale (day int); GRANT USAGE ON SCHEMA "Sales" TO PUBLIC;
RESET ROLE; CREATE ROLE SHOP_write LOGIN; COMMENT ON ROLE SHOP_write IS '{"owner":"them"}'; CREATE ROLE analyst_of_SHOP LOGIN; CREATE ROLE visitor_of_SHOP LOGIN;
SET ROLE FORMER; GRANT SELECT ON "Sales".sale, note TO analyst_of_SHOP"#;

// --- [TYPES] ---------------------------------------------------------------------------

enum FirstRun {
    CutAtEachAnswer,
    Beside(fn(&Takeover) -> LocalBoxFuture<'_, Result<(), Box<dyn Error>>>),
}

struct Former {
    administrator: Administrator = Administrator::Superuser,
    is_app: bool = false,
    role: &'static str = "former_of_SHOP",
    objects: &'static str = "SELECT",
    others: &'static [&'static str] = &[],
    staying: &'static [&'static str] = &[],
}

impl Former {
    async fn is_replaced(&self, server: &SharedServer, point: &Arc<Failpoint>, first_run: impl AsyncFnOnce(&Takeover) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
        let takeover = Takeover::prepare(server, self).await?;
        first_run(&takeover).await?;
        let Takeover { app, former } = &takeover;
        app.reconcile(app.adopting()).await?;
        assert_eq!([app.left(app.adopting()).await?, app.left(app.spec()).await?], [None, None], "one more adoption, and the database as our own, {point}");
        let enters = [takeover.enter().await.is_ok(), app.admits(former).await?];
        assert_eq!(enters, [false, *former == app.roles.writer], "whether the former and the recorded password of the former owner open the database, {point}");
        let read = sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_one(&mut app.login(&app.roles.writer).await?).await?;
        let others = self.others.iter().map(|role| app.named(role));
        for role in Some(former.clone()).filter(|former| app.roles.iter().all(|role| role != former)).into_iter().chain(others) {
            app.execute(format!("DROP ROLE {role}")).await?;
        }
        app.pool.close().await;
        let staying = self.staying.iter().map(|role| app.named(role)).collect::<Vec<_>>();
        assert_eq!((read.as_str(), app.drop_databases().await?), ("kept", staying), "the row of the former owner, and what a drop leaves, {point}");
        Ok(())
    }
}

struct Takeover {
    app: App,
    former: String,
}

impl Takeover {
    async fn prepare(server: &SharedServer, Former { administrator, is_app, role, objects, .. }: &Former) -> Result<Self, Box<dyn Error>> {
        const NOTE: &str = "CREATE TABLE note (id int GENERATED ALWAYS AS IDENTITY, body text); INSERT INTO note (body) VALUES ('kept')";
        let app = App::on(server, "us").administered_by(*administrator).await?;
        let former = app.named(role);
        if *is_app {
            app.reconcile(app.spec()).await?;
            sqlx::raw_sql(NOTE).execute(&mut app.login(&former).await?).await?;
            return Ok(Self { app: App { roles: RoleNames::derived(&app.named("SHOP_next")), ..app }, former });
        }
        server.administer(format!("SET ROLE {}; CREATE ROLE {former} LOGIN PASSWORD 'by hand'", app.server().administrator.user)).await?;
        app.made_by_hand(&former, &format!("{NOTE}; GRANT SELECT ON note TO {former}; {}", app.named(objects).replace("FORMER", &former))).await?;
        Ok(Self { app, former })
    }

    async fn enter(&self) -> Result<PgConnection, sqlx::Error> { login(self.app.database.server.port, &self.former, &"by hand".into(), &self.app.name).await }

    async fn cut(&self, point: &Arc<Failpoint>) -> Result<(), Box<dyn Error>> {
        let spec = self.app.server_spec(self.app.adopting());
        self.app.cut(point, async |server: Server<'_>| server.reconcile(&spec).await).await?;
        let is_taken = self.app.value::<bool>("SELECT shobj_description(oid, 'pg_database') IS NOT NULL FROM pg_database WHERE datname = current_database()").await?;
        let working = async { sqlx::query_scalar::<_, String>("UPDATE note SET body = body RETURNING body").fetch_one(&mut self.enter().await?).await };
        let worked = working.await;
        assert!(is_taken || worked.as_ref().is_ok_and(|body| body == "kept"), "{worked:?} for the program of a database that is still its own, {point}");
        Ok(())
    }

    async fn beside_an_open_transaction(&self) -> Result<(), Box<dyn Error>> {
        let (app, mut program) = (&self.app, self.enter().await?);
        sqlx::raw_sql("BEGIN; SELECT").execute(&mut program).await?;
        let (server, spec) = (Server { drain: Duration::from_millis(500), ..app.server() }, app.server_spec(app.adopting()));
        let failures = server.apply(&planned(&server, &spec).await?).await;
        assert_eq!(failures.into_keys().collect::<Vec<_>>(), [Subject::Role(self.former.clone())], "what an adoption beside an open transaction leaves undone");
        assert!(app.admits(&app.roles.writer).await?, "the app has no login to the database it took over");
        sqlx::raw_sql("COMMIT").execute(&mut program).await?;
        app.reconcile(app.adopting()).await?;
        assert!(program.ping().await.is_err(), "the program goes on after the next run");
        Ok(())
    }

    async fn in_a_deadlock(&self) -> Result<(), Box<dyn Error>> {
        let app = &self.app;
        let mut open = app.pool.begin().await?;
        sqlx::raw_sql("SET LOCAL deadlock_timeout = '1h'; SELECT nextval('note_id_seq')").execute(&mut *open).await?;
        let writing = async {
            until(&app.pool, "EXISTS (SELECT FROM pg_locks JOIN pg_database d ON d.oid = database WHERE datname = current_database() AND NOT granted)").await?;
            sqlx::raw_sql("INSERT INTO note (body) VALUES ('kept')").execute(&mut *open).await?;
            Ok::<_, Box<dyn Error>>(open.commit().await?)
        };
        both(writing, async { Ok(app.reconcile(app.adopting()).await?) }).await?;
        until(&app.pool, "(SELECT deadlocks > 0 FROM pg_stat_database WHERE datname = current_database())").await
    }

    async fn with_its_mappings(&self) -> Result<(), Box<dyn Error>> {
        let app = &self.app;
        app.reconcile(app.adopting()).await?;
        let mappings = "SELECT usename::text, umoptions FROM pg_user_mappings ORDER BY srvname = 'other'";
        let mappings = sqlx::query_as::<_, (String, Option<Vec<String>>)>(mappings).fetch_all(&app.pool).await?;
        let options = [None, Some(["user=a b", r"password=x='y\z"].map(str::to_owned).to_vec())];
        assert_eq!(mappings, options.map(|options| (app.roles.writer.clone(), options)), "the mapping of the oddly named server, and the one with a password");
        Ok(())
    }

    async fn with_its_guests(&self) -> Result<(), Box<dyn Error>> {
        let app = &self.app;
        let guests @ [analyst, _, group] = &["analyst_of_SHOP", "visitor_of_SHOP", "SHOP_write"].map(|guest| app.named(guest));
        app.execute(guests.each_ref().map(|guest| format!("ALTER ROLE {guest} PASSWORD '{PASSWORD}'")).join("; ")).await?;
        app.reconcile(app.adopting()).await?;
        sqlx::raw_sql(r#"SELECT FROM "Sales".sale; SELECT FROM note"#).execute(&mut app.login(analyst).await?).await?;
        assert_eq!(app.admitted(guests).await?, [analyst], "who enters beside somebody without a right, and a group of another owner under our name");
        let held = format!("SELECT count(*) FROM pg_shdepend WHERE refclassid = 'pg_authid'::regclass AND refobjid = '{group}'::regrole");
        let functions = "SELECT string_agg(DISTINCT pg_get_userbyid(proowner)::text, ' ') FROM pg_proc WHERE pronamespace = 'wal_positions'::regnamespace";
        assert_eq!((app.value::<i64>(held).await?, app.value::<String>(functions).await?.as_str()), (0, ADMINISTRATOR), "rights of that group, and who owns the functions of the library");
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl App {
    fn named(&self, text: &str) -> String { text.replace("SHOP", &self.name) }

    fn issued<'login>(&'login self, user: &'login str) -> IssuedLogin<'login> {
        IssuedLogin { user, principal: Principal::Role(&self.roles.writer), password: self.server.password, database: &self.name }
    }

    fn client<'login>(&'login self, editing: &'login str, viewing: &'login str) -> Client<'login> {
        let login = |user, principal| IssuedLogin { principal, ..self.issued(user) };
        Client { login: login(editing, Principal::Editor(&self.roles)), reader: Some(login(viewing, Principal::Viewer(&self.roles))), demand: Demand::default() }
    }

    async fn made_by_hand(&self, owner: &str, objects: &str) -> Result<(), sqlx::Error> {
        self.server.administer(format!("CREATE DATABASE {} OWNER {owner}", self.name)).await?;
        self.execute(format!("SET ROLE {owner}; {objects}; RESET ROLE")).await
    }

    async fn admitted<'role>(&self, roles: impl IntoIterator<Item = &'role String>) -> Result<Vec<&'role String>, sqlx::Error> {
        let mut admitted = Vec::new();
        for role in roles {
            admitted.extend(self.admits(role).await?.then_some(role));
        }
        Ok(admitted)
    }

    async fn cut(&self, point: &Arc<Failpoint>, program: impl AsyncFnOnce(Server<'_>) -> Result<(), PostgresError>) -> Result<(), Box<dyn Error>> {
        let (port, _proxy) = wire::postgres(format!("127.0.0.1:{}", self.database.server.port), point).await?;
        let server = self.server();
        let administrator = zirbana_postgres::Connection { port: NonZero::new(port).ok_or("the proxy has no port")?, ..server.administrator };
        Box::pin(point.run(program(Server { administrator, ..server }))).await.transpose()?;
        let unfinished = format!("SELECT FROM pg_stat_activity WHERE state = 'active' AND pid <> pg_backend_pid() AND (datname = '{0}' OR strpos(query, '{0}') > 0)", self.name);
        until(&self.database.server.connect(ADMINISTRATOR), format!("NOT EXISTS ({unfinished})")).await
    }
}

async fn allows(session: &mut PgConnection, action: &'static str) -> Result<bool, sqlx::Error> {
    let mut transaction = session.begin_with("BEGIN READ WRITE").await?;
    let refused = sqlstate(sqlx::raw_sql(action).execute(&mut *transaction).await)?;
    transaction.rollback().await?;
    match refused.as_deref() {
        None => Ok(true),
        Some("42501") => Ok(false),
        Some(other) => Err(sqlx::Error::Protocol(format!("SQLSTATE {other} in place of an answer about privileges"))),
    }
}

async fn allowed(app: &App, role: &str) -> Result<BTreeSet<&'static str>, sqlx::Error> {
    let Some(mut session) = app.enter(role).await? else { return Ok(BTreeSet::new()) };
    let mut permissions = BTreeSet::new();
    for action in up_to(ACTIONS.len()) {
        permissions.extend(allows(&mut session, action).await?.then_some(action));
    }
    session.close().await.map(|()| permissions)
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn up_to(level: usize) -> BTreeSet<&'static str> { ACTIONS.into_iter().take(level).flat_map(|actions| actions.split("; ")).collect() }

async fn create(app: &App) -> Result<(), PostgresError> { app.reconcile(app.spec()).await }
async fn adopt(app: &App) -> Result<(), PostgresError> { app.reconcile(app.adopting()).await }
async fn read(app: &App) -> Result<(), PostgresError> { app.reconcile(app.reading(app)).await }
async fn retire(app: &App) -> Result<(), PostgresError> { app.server().reconcile(&ServerSpec { recorded: &app.recorded(), .. }).await }
async fn remove(app: &App) -> Result<(), PostgresError> { app.drop_databases().await.map(drop) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RIGHTS]

#[tokio::test]
async fn each_login_does_what_its_role_states_and_no_more_whatever_was_done_by_hand() -> Result<(), Box<dyn Error>> {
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
    const ELEVATED: &str = "SELECT bool_or(rolsuper OR rolcreatedb OR rolcreaterole OR rolreplication OR rolbypassrls) FROM pg_roles WHERE starts_with(rolname, current_database())";
    const SESSION: &str = "SELECT concat_ws(' ', current_user, current_setting('default_transaction_read_only'), current_setting('work_mem'), current_setting('temp_file_limit') <> '-1')";
    let app = App { extensions: BTreeMap::from([("vector".to_owned(), None)]), ..App::new("tests")? };
    let [guest, stranger, by_hand] = ["guests", "tests", "nobody"].map(|owner| app.beside(owner));
    let [successor, sender, editing, viewing] = &["next", "sender", "editing", "viewing"].map(|purpose| format!("{}_{purpose}", app.name));
    let (name, RoleNames { writer, reader, owner, .. }) = (&app.name, &app.roles);
    stranger.reconcile(stranger.spec()).await?;
    app.reconcile(app.with(&Folder::new(OBJECTS))).await?;
    let mut serving = ServerSpec {
        issued: vec![app.issued(successor)],
        logins: vec![LoginSpec { role: sender, direct_connections: 1, pooled_clients: BTreeMap::new(), .. }],
        clients: vec![app.client(editing, viewing)],
        ..app.server_spec(app.creating(Contents { schema: Some(Desired::Unchanged), ..app.contents() }))
    };
    serving.credentials.insert(sender, app.server.password);
    app.server().reconcile(&serving).await?;
    guest.reconcile(guest.reading(&app)).await?;
    app.execute("CREATE SCHEMA observed; CREATE TABLE observed.job ()").await?;
    by_hand.made_by_hand(writer, "CREATE TABLE note ()").await?;
    app.server.administer(format!("REVOKE ALL ON DATABASE {} FROM PUBLIC", by_hand.name)).await?;

    let ours = [(writer, 2), (reader, 1), (successor, 2), (sender, 0), (editing, 2), (viewing, 1)];
    let others = [(&guest.roles.writer, 2), (&guest.roles.reader, 1), (&stranger.roles.writer, 0)];
    let expected = ours.into_iter().chain(others).map(|(role, level)| (role, up_to(level))).collect::<Vec<_>>();
    let standing = async || {
        let mut rights = Vec::new();
        for &(role, _) in &expected {
            rights.push((role, allowed(&app, role).await?));
        }
        let elsewhere = [stranger.admitted(ours.map(|(role, _)| role)).await?, by_hand.admitted(ours.map(|(role, _)| role)).await?];
        Ok::<_, sqlx::Error>((rights, elsewhere, app.value::<bool>(ELEVATED).await?))
    };
    let granted = (expected.clone(), [vec![], vec![writer, successor]], false);
    assert_eq!(standing().await?, granted, "what each login may do in the database, who enters that of another app and one the app got by hand, and whether anybody can change the server");

    let each = |change: &str| ours.map(|(role, _)| change.replace("OURS", role).replace("THEIRS", &stranger.name)).join("; ");
    let drifts = [
        format!(
            "GRANT ALL ON DATABASE {name} TO PUBLIC; GRANT ALL ON SCHEMA public, archive TO PUBLIC; GRANT ALL ON ALL TABLES IN SCHEMA public, archive TO PUBLIC;
             GRANT ALL ON ALL SEQUENCES IN SCHEMA public TO PUBLIC; GRANT ALL ON ALL ROUTINES IN SCHEMA public TO PUBLIC; ALTER DEFAULT PRIVILEGES FOR ROLE {owner} GRANT ALL ON TABLES TO PUBLIC;
             GRANT UPDATE (body) ON note TO {reader}; GRANT ALL ON note TO {writer} WITH GRANT OPTION; SET ROLE {writer}; GRANT UPDATE ON note TO {reader}; RESET ROLE;
             GRANT {owner} TO {writer}, {reader}"
        ),
        format!(
            "REVOKE ALL ON DATABASE {name} FROM {writer}, {reader}; REVOKE ALL ON SCHEMA public, archive FROM {writer}, {reader}; ALTER ROLE {reader} IN DATABASE {name} RESET ALL;
             REVOKE ALL ON ALL TABLES IN SCHEMA public, archive FROM {writer}, {reader}; REVOKE ALL ON ALL SEQUENCES IN SCHEMA public FROM {writer}, {reader};
             REVOKE ALL ON ALL ROUTINES IN SCHEMA public FROM {writer}, {reader}"
        ),
        each("ALTER ROLE OURS SUPERUSER CREATEDB CREATEROLE REPLICATION BYPASSRLS"),
        each("ALTER ROLE OURS PASSWORD 'by hand'"),
        each("ALTER ROLE OURS VALID UNTIL '2001-01-01'"),
        each("ALTER ROLE OURS NOLOGIN"),
        each("ALTER ROLE OURS CONNECTION LIMIT 0"),
        each("GRANT THEIRS TO OURS"),
        each("GRANT CONNECT ON DATABASE THEIRS TO OURS"),
        format!("REVOKE {writer} FROM {successor}; ALTER ROLE {writer} SET work_mem = '7MB'"),
    ];
    for drift in drifts {
        app.execute(drift.as_str()).await?;
        assert_ne!(standing().await?, granted, "what nobody noticed of `{drift}`");
        app.server().reconcile(&serving).await?;
        assert_eq!(standing().await?, granted, "what each login may do once `{drift}` is repaired");
        assert_eq!([left(&app.server(), &serving).await?, guest.left(guest.reading(&app)).await?], [None, None], "the next plan of the app, and of the one that reads its database");
    }

    let mut sessions = Vec::new();
    for role in [writer, successor, reader] {
        sessions.push(sqlx::query_scalar::<_, String>(SESSION).fetch_one(&mut app.login(role).await?).await?);
    }
    let writing = format!("{writer} off 7MB t");
    assert_eq!(sessions, [writing.clone(), writing, format!("{reader} on 4MB t")], "whom a session acts as, whether it starts read-only, its memory, and whether its files have a limit");
    guest.reconcile(guest.spec()).await?;
    assert!(!app.admits(&guest.roles.writer).await?, "an app with a database of its own enters the one it read before");
    Ok(())
}

#[tokio::test]
async fn a_supplier_of_the_oldest_version_loses_what_was_granted_by_hand_and_shows_its_next_administrator_nothing_to_change() -> Result<(), Box<dyn Error>> {
    let app = App::on(&SharedServer::of_the_oldest_version()?, "tests").administered_by(Administrator::Supplied).await?;
    let (stranger, next) = (App { administrator: app.administrator.clone(), ..app.beside("tests") }, app.beside("tests").administered_by(Administrator::Supplied).await?);
    let (RoleNames { writer, reader, .. }, successor) = (&app.roles, &format!("{}_next", app.name));
    let spec = ServerSpec { issued: vec![app.issued(successor)], other_sessions: 960, ..app.server_spec(app.spec()) };
    stranger.reconcile(stranger.spec()).await?;
    app.server().reconcile(&spec).await?;
    app.execute(format!(
        "ALTER DEFAULT PRIVILEGES FOR ROLE {writer} REVOKE SELECT ON TABLES FROM {reader}; ALTER DEFAULT PRIVILEGES FOR ROLE {writer} GRANT INSERT ON TABLES TO PUBLIC;
         GRANT CONNECT ON DATABASE {} TO {writer}, {successor}",
        stranger.name
    ))
    .await?;
    assert_eq!(stranger.admitted([writer, successor]).await?, [writer, successor], "who enters the database of a neighbor that was opened by hand");
    app.server().reconcile(&spec).await?;
    assert_eq!(stranger.admitted([writer, successor]).await?, [""; 0], "once that is taken back");

    sqlx::raw_sql("CREATE TABLE visit (); CREATE SCHEMA schema_versions; CREATE TABLE schema_versions.version ()").execute(&mut app.login(writer).await?).await?;
    let mut session = app.login(reader).await?;
    let mut permitted = async |action| allows(&mut session, action).await;
    assert_eq!([permitted("SELECT FROM visit").await?, permitted("INSERT INTO visit DEFAULT VALUES").await?], [true, false], "whether a reader reads a new table at once, and writes to it");
    app.execute("GRANT ALL ON visit TO PUBLIC").await?;
    app.server().reconcile(&spec).await?;
    let open = [permitted("INSERT INTO visit DEFAULT VALUES").await?, permitted("SELECT FROM schema_versions.version").await?];
    assert_eq!(open, [false; 2], "whether a table that was opened to everybody stays open, and the records of the library as they were made");
    assert_eq!(left(&app.server(), &spec).await?, None, "the next plan");

    let [first, second] = [&app, &next].map(|app| app.server().administrator.user);
    app.server.administer(format!("GRANT {writer}, {reader}, {successor} TO {second} WITH ADMIN OPTION; SET ROLE {first}; GRANT {reader} TO {successor}")).await?;
    let mut sessions = Vec::new();
    while let Some(session) = app.enter(reader).await? {
        sessions.push(session);
    }
    let plan = planned(&next.server(), &spec).await?;
    let changes = plan.roles.into_values().flat_map(|role| role.changes).collect::<Vec<_>>();
    assert_eq!(changes, [], "for a login with a right that only the former administrator can revoke, and one whose {} sessions are all taken", sessions.len());
    Ok(())
}

// --- [LOGINS]

#[rstest]
#[tokio::test]
async fn logins_end_with_their_app_and_its_clients_go_on_until_they_are_ended(#[values(Administrator::Superuser, Administrator::Supplied)] administrator: Administrator) -> Result<(), Box<dyn Error>> {
    let app = App::new("tests")?.administered_by(administrator).await?;
    let (server, RoleNames { writer, reader, .. }) = (app.server(), &app.roles);
    let [successor, editing, viewing] = &["next", "editing", "viewing"].map(|purpose| format!("{}_{purpose}", app.name));
    server.reconcile(&ServerSpec { issued: vec![app.issued(successor)], ..app.server_spec(app.spec()) }).await?;
    let retained = app.acquiring(Acquisition::Retain { schema: false });
    server.reconcile(&ServerSpec { clients: vec![app.client(editing, viewing)], ..app.server_spec(retained) }).await?;
    let [mut own, mut issued] = [app.login(writer).await?, app.login(successor).await?];
    sqlx::raw_sql("CREATE TABLE note (body text); INSERT INTO note VALUES ('first')").execute(&mut issued).await?;
    app.server.administer(format!("ALTER ROLE {writer} NOLOGIN PASSWORD NULL")).await?;

    let recorded = app.recorded();
    let retired = ServerSpec { recorded: &recorded, issued: vec![app.issued(successor)], clients: vec![app.client(editing, viewing)], .. };
    server.reconcile(&retired).await?;
    assert_eq!(left(&server, &retired).await?, None, "the plan once the app is gone");
    assert_eq!([own.ping().await.is_err(), issued.ping().await.is_err()], [true; 2], "whether sessions ended, one of them after its login was cut off by a retirement that stopped there");
    assert_eq!(app.admitted([writer, reader, successor, editing, viewing]).await?, [editing, viewing], "who still enters");
    sqlx::raw_sql("UPDATE note SET body = 'edited'").execute(&mut app.login(editing).await?).await?;
    let mut viewer = app.login(viewing).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_one(&mut viewer).await?, "edited", "what a client reads of what another wrote");

    sqlx::raw_sql("BEGIN READ WRITE; SELECT lo_from_bytea(7, 'a photo'); COMMIT; SET idle_in_transaction_session_timeout = 0; BEGIN; SELECT 1").execute(&mut viewer).await?;
    for _ in ["at first", "again"] {
        server.remove_login(viewing, OpenTransactions::End).await?;
    }
    assert!(viewer.ping().await.is_err(), "an open transaction keeps the session of a client that was ended");
    assert_eq!(app.value::<String>("SELECT pg_get_userbyid(lomowner)::text FROM pg_largeobject_metadata WHERE oid = 7").await?, *writer, "who owns what the client made");
    app.pool.close().await;
    server.drop_databases(&retired).await?;
    assert_eq!(app.remaining().await?, [""; 0], "after the drop of the database");
    Ok(())
}

#[tokio::test]
async fn a_client_of_an_app_that_reads_the_database_of_another_goes_on_when_that_app_leaves() -> Result<(), Box<dyn Error>> {
    let [first, next] = ["CREATE TABLE note (body text);\n", "CREATE TABLE note (body text);\nCREATE TABLE sale (day int);\n"].map(Folder::new);
    let app = App::declaring(&first).await?;
    let (guest, viewing, server) = (app.beside("tests"), format!("{}_viewing", app.name), app.server());
    let clients = vec![Client { login: IssuedLogin { principal: Principal::Viewer(&guest.roles), ..app.issued(&viewing) }, reader: None, demand: Demand::default() }];
    let recorded = guest.recorded();
    let reading = ServerSpec { clients: clients.clone(), ..guest.server_spec(guest.reading(&app)) };
    let left_behind = ServerSpec { recorded: &recorded, clients: clients.clone(), ..app.server_spec(app.acquiring(Acquisition::Retain { schema: true })) };
    let changing = ServerSpec { recorded: &recorded, clients, ..app.server_spec(app.with(&next)) };
    for (spec, tables) in [(reading, "note"), (left_behind, "note"), (changing, "note, sale")] {
        server.reconcile(&spec).await?;
        assert_eq!(left(&server, &spec).await?, None, "the next plan");
        sqlx::raw_sql(AssertSqlSafe(format!("SELECT FROM {tables}"))).execute(&mut app.login(&viewing).await?).await?;
    }
    assert_eq!(app.admitted([&guest.roles.writer, &guest.roles.reader]).await?, [""; 0], "logins of the app that left");
    Ok(())
}

#[tokio::test]
async fn logins_of_ours_that_nobody_calls_valid_end_and_those_of_others_stay() -> Result<(), Box<dyn Error>> {
    let app = App::new("retiring")?.administered_by(Administrator::Supplied).await?;
    let (server, RoleNames { writer, reader, .. }) = (app.server(), &app.roles);
    let [former, visitor] = &["former", "visitor"].map(|purpose| format!("{}_{purpose}", app.name));
    server.reconcile(&ServerSpec { issued: vec![app.issued(former)], ..app.server_spec(app.spec()) }).await?;
    app.server.administer(format!("CREATE ROLE {visitor} LOGIN PASSWORD '{PASSWORD}'; GRANT CONNECT ON DATABASE {} TO {visitor}", app.name)).await?;
    let mut open = app.login(former).await?;
    sqlx::raw_sql("BEGIN; SELECT").execute(&mut open).await?;
    for (valid, ended, admitted) in [(vec![writer], vec![reader, former], vec![writer, visitor]), (vec![], vec![writer], vec![visitor])] {
        let valid = valid.into_iter().map(String::as_str).collect();
        assert_eq!(server.end_other_logins(&valid).await?, ended.into_iter().cloned().collect(), "logins that ended beside {valid:?}");
        assert_eq!(app.admitted([writer, reader, former, visitor]).await?, admitted, "who enters once {valid:?} alone are valid");
    }
    assert!(open.ping().await.is_err(), "an open transaction of a login that ended");
    Ok(())
}

#[tokio::test]
async fn a_promoted_server_admits_the_valid_logins_and_those_somebody_made_by_hand() -> Result<(), Box<dyn Error>> {
    let own = OwnServer::start().await?;
    let (server, port) = (own.server(), own.port);
    own.execute(ADMINISTRATOR, &["CREATE DATABASE shop", "CREATE ROLE writer; CREATE ROLE reader; CREATE ROLE visitor LOGIN PASSWORD 'visitor'"]).await?;
    let [first, second, by_hand] = ["first", "second", "visitor"].map(SecretString::from);
    let of = |user, password| Login { user, password };
    let client = |user, principal: &'static str| ClientLogin { login: of(user, &first), principal: principal.into(), acts_as_principal: principal == "writer" };
    let before = ValidLogins {
        administrator: of(ADMINISTRATOR, &own.password),
        roles: vec![of("writer", &first), of("reader", &first), of("archivist", &first)],
        clients: vec![client("app", "writer"), client("guest", "viewer")],
        ..
    };
    let incomplete = server.restore_logins(&before).await.map_err(|failure| failure.to_string());
    assert!(incomplete.as_ref().is_err_and(|failure| ["viewer", "guest", "archivist"].iter().all(|lost| failure.contains(lost))), "{incomplete:?} without two roles that were lost");
    let mut sessions = [login(port, "writer", &first, "shop").await?, login(port, "app", &first, "shop").await?];

    own.execute(ADMINISTRATOR, &["CREATE ROLE viewer"]).await?;
    let after = ValidLogins {
        administrator: of("operator", &second),
        roles: vec![of("writer", &second)],
        clients: vec![client("guest", "viewer")],
        services: vec![ServiceLogin { service: Service::Replication, login: of("follower", &first) }, ServiceLogin { service: Service::Routing, login: of("router", &second) }],
        ..
    };
    for ended in [&["app", "reader"][..], &[]] {
        assert_eq!(server.restore_logins(&after).await?, ended.iter().map(|&user| user.to_owned()).collect(), "logins of nobody any more, and a repeat");
    }
    for session in &mut sessions {
        assert!(session.ping().await.is_err(), "a session of a login that ended, or with a password before the present one");
    }
    let valid = [("writer", &second), ("guest", &first), ("follower", &first), ("router", &second), ("operator", &second), ("visitor", &by_hand)];
    let ended = [("writer", &first), ("reader", &first), ("app", &first), (ADMINISTRATOR, &own.password)];
    let mut entered = Vec::new();
    for (user, password) in valid.into_iter().chain(ended) {
        entered.extend(sqlstate(login(port, user, password, "shop").await)?.is_none().then_some(user));
    }
    assert_eq!(entered, valid.map(|(user, _)| user), "who signs in with the present or a former password");
    Ok(())
}

// --- [OWNERSHIP]

#[rstest]
#[tokio::test]
async fn a_database_cut_off_at_any_answer_is_finished_by_its_repeat_and_gone_after_a_drop(#[values(true, false)] is_wanted: bool) -> Result<(), Box<dyn Error>> {
    let shared = SharedServer::of_this_run()?;
    let swept = sweep(Fault::CrashAfter, 12, async |point| {
        let app = App::on(&shared, "tests");
        let (spec, recorded) = (app.server_spec(app.spec()), app.recorded());
        let making = async |server: Server<'_>| {
            server.reconcile(&spec).await?;
            server.drop_databases(&ServerSpec { recorded: &recorded, .. }).await
        };
        app.cut(point, making).await?;
        if is_wanted {
            app.reconcile(app.spec()).await?;
            assert!(app.admits(&app.roles.writer).await?, "no login after the repeat, {point}");
            assert_eq!(app.left(app.spec()).await?, None, "after the repeat, {point}");
        }
        assert_eq!(app.drop_databases().await?, [""; 0], "after the drop, {point}");
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(())
}

#[rstest]
#[case::creation_over_a_database_of_another(create, [Some("them"), Some("us"), Some("us")], Some(0))]
#[case::creation_over_a_database_made_by_hand(create, [None, Some("us"), Some("us")], Some(0))]
#[case::creation_with_the_writer_of_another(create, [Some("us"), Some("them"), Some("us")], Some(1))]
#[case::creation_with_an_unmarked_reader(create, [Some("us"), Some("us"), None], Some(2))]
#[case::adoption_of_a_database_of_another(adopt, [Some("them"), Some("us"), Some("us")], Some(0))]
#[case::adoption_with_the_writer_of_another(adopt, [None, Some("them"), None], Some(1))]
#[case::reading_with_an_unmarked_writer(read, [Some("them"), None, Some("us")], Some(1))]
#[case::retirement_of_logins_we_never_marked(retire, [Some("us"), Some("them"), None], None)]
#[case::removal_of_a_database_of_another(remove, [Some("them"), Some("us"), Some("us")], Some(0))]
#[case::removal_with_an_unmarked_writer(remove, [Some("us"), None, Some("us")], Some(1))]
#[case::adoption_with_a_writer_who_is_used_elsewhere(adopt, [None; 3], Some(1), "ALTER ROLE OURS SUPERUSER", |database: &str| vec![RoleUse::Superuser, RoleUse::Owner(database.to_owned())])]
#[case::removal_of_an_app_that_owns_a_table_elsewhere(
    remove, [Some("us"); 3], Some(0),
    "ALTER DEFAULT PRIVILEGES FOR ROLE OURS GRANT SELECT ON TABLES TO OURS_read; CREATE EXTENSION postgres_fdw; CREATE SERVER other FOREIGN DATA WRAPPER postgres_fdw;
     CREATE USER MAPPING FOR OURS SERVER other"
)]
#[tokio::test]
async fn a_request_that_meets_what_is_not_ours_names_it_changes_nothing_and_goes_through_once_that_is_gone(
    #[case] request: impl AsyncFn(&App) -> Result<(), PostgresError>,
    #[case] owners: [Option<&str>; 3],
    #[case] refused: Option<usize>,
    #[case(opt)] elsewhere: Option<&str>,
    #[case(default(|_: &str| Vec::new()))] uses: fn(&str) -> Vec<RoleUse>,
) -> Result<(), Box<dyn Error>> {
    const CATALOG: &str = "
        SELECT string_agg(jsonb_pretty(fact), E'\n' ORDER BY fact::text) FROM (
            SELECT to_jsonb(d) - '{datfrozenxid,datminmxid}'::text[] || jsonb_build_object('comment', shobj_description(oid, 'pg_database')) FROM pg_database d WHERE datname = $1
            UNION ALL SELECT to_jsonb(r) || jsonb_build_object('comment', shobj_description(oid, 'pg_authid')) FROM pg_authid r WHERE starts_with(rolname::text, $1)
            UNION ALL SELECT to_jsonb(s) FROM pg_db_role_setting s WHERE setdatabase = (SELECT oid FROM pg_database WHERE datname = $1)
        ) facts(fact)";
    let app = App::new("us")?;
    let (other, RoleNames { writer, reader, .. }) = (app.server.database("other").await?, &app.roles);
    let subjects = [format!("database `{}`", app.name), format!("role `{writer}`"), format!("role `{reader}`")];
    app.server.administer(format!("CREATE ROLE {writer} LOGIN; CREATE ROLE {reader} LOGIN")).await?;
    app.server.administer(format!("CREATE DATABASE {}", app.name)).await?;
    for (subject, owner) in subjects.iter().zip(owners) {
        let comment = owner.map_or_else(|| "NULL".to_owned(), |owner| format!("'{}'", json!({ "owner": owner })));
        app.server.administer(format!("COMMENT ON {} IS {comment}", subject.replace('`', ""))).await?;
    }
    if let Some(elsewhere) = elsewhere {
        other.execute(format!("CREATE TABLE note (); ALTER TABLE note OWNER TO {writer}; {}", elsewhere.replace("OURS", writer))).await?;
    }
    let administrator = app.server.connect(ADMINISTRATOR);
    let catalog = async || sqlx::query_scalar::<_, Option<String>>(CATALOG).bind(&app.name).fetch_one(&administrator).await;
    let before = catalog().await?;
    let refusal = match request(&app).await {
        Ok(()) => None,
        Err(PostgresError::Refused { subject, .. }) => Some((subject, Vec::new())),
        Err(PostgresError::Refusal { reason: Refusal::ForeignRole { role, uses }, .. }) => Some((format!("role `{role}`"), uses)),
        Err(failure) => return Err(failure.into()),
    };
    let expected = refused.and_then(|object| subjects.get(object)).map(|subject| (subject.clone(), uses(&other.name)));
    assert_eq!((refusal, catalog().await?), (expected, before), "what is refused with what else its role is used for, and the server afterwards");
    if elsewhere.is_some() {
        other.execute(format!("DROP TABLE note; ALTER ROLE {writer} NOSUPERUSER")).await?;
        request(&app).await?;
    }
    Ok(())
}

// --- [TAKEOVER]

#[rstest]
#[case::of_a_program_named_as_our_writer(Former { role: "SHOP", .. }, FirstRun::CutAtEachAnswer)]
#[case::of_a_program_named_as_our_owner(Former { role: "SHOP_owner", .. }, FirstRun::CutAtEachAnswer)]
#[case::of_a_program_named_as_our_group(Former { role: "SHOP_write", .. }, FirstRun::CutAtEachAnswer)]
#[case::of_another_app_of_ours(Former { is_app: true, role: "SHOP", staying: &["SHOP_read"], .. }, FirstRun::CutAtEachAnswer)]
#[case::with_a_right_another_role_gave_at_a_supplier(
    Former { administrator: Administrator::Supplied, objects: GIVEN_BY_ANOTHER, others: &["other_of_SHOP"], .. },
    FirstRun::CutAtEachAnswer
)]
#[case::beside_a_transaction_of_an_owner(Former { role: "SHOP_owner", .. }, FirstRun::Beside(|takeover| takeover.beside_an_open_transaction().boxed_local()))]
#[case::beside_a_transaction_of_a_group(Former { role: "SHOP_write", .. }, FirstRun::Beside(|takeover| takeover.beside_an_open_transaction().boxed_local()))]
#[case::in_a_deadlock_with_the_program(Former { .. }, FirstRun::Beside(|takeover| takeover.in_a_deadlock().boxed_local()))]
#[case::with_objects_of_every_kind(Former { objects: EVERY_KIND, .. }, FirstRun::Beside(|takeover| takeover.with_its_mappings().boxed_local()))]
#[case::shared_with_others(Former { objects: SHARED, staying: &["SHOP_write"], .. }, FirstRun::Beside(|takeover| takeover.with_its_guests().boxed_local()))]
#[tokio::test]
async fn a_database_is_taken_over_whole_and_leaves_its_former_owner_nothing_whatever_disturbs_the_first_run(#[case] former: Former, #[case] first_run: FirstRun) -> Result<(), Box<dyn Error>> {
    let server = SharedServer::of_this_run()?;
    match first_run {
        FirstRun::Beside(disturbance) => Box::pin(former.is_replaced(&server, &Failpoint::off(), disturbance)).await,
        FirstRun::CutAtEachAnswer => {
            let swept = sweep(Fault::CrashAfter, 12, async |point| Box::pin(former.is_replaced(&server, point, async |takeover: &Takeover| takeover.cut(point).await)).await);
            Ok(swept.await.map_err(|broken| broken.to_string())?)
        }
    }
}
