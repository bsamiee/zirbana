use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use zirbana_faults::{Failpoint, Fault, sweep, wire};
use zirbana_postgres::databases::{Acquisition, Applied, DatabaseChange, Refusal, Subject};
use zirbana_postgres::installation::{ADMINISTRATOR, RoleNames};
use zirbana_postgres::roles::{Attribute, Client, Excess, IssuedLogin, LoginSpec, LoginState, OpenTransactions, PooledLogin, PoolerChanges, Principal, RoleChange, RoleUse};
use zirbana_postgres::{DatabaseSpec, Demand, Hosting, PostgresError, Server, ServerSpec};
use zirbana_postgres_tests::{Database, PASSWORD, SharedServer, both, login, oldest_server, sqlstate, until};

use super::{Administrator, App, Folder, left, planned};
use crate::fixtures::database_spec;

// --- [FIXTURES] ------------------------------------------------------------------------

impl App {
    fn issued<'login>(&'login self, user: &'login str) -> IssuedLogin<'login> {
        IssuedLogin { user, principal: Principal::Role(&self.roles.writer), password: self.server.password, database: &self.name }
    }

    fn client<'login>(&'login self, [editing, viewing]: &'login [String; 2]) -> Client<'login> {
        let login = |user, principal| IssuedLogin { principal, ..self.issued(user) };
        Client { login: login(editing, Principal::Editor(&self.roles)), reader: Some(login(viewing, Principal::Viewer(&self.roles))), demand: Demand::default() }
    }

    async fn made_by_hand(&self, owner: &str, objects: &str) -> Result<(), sqlx::Error> {
        self.server.administer(format!("CREATE DATABASE {} OWNER {owner}", self.name)).await?;
        self.execute(format!("SET ROLE {owner}; {objects}; RESET ROLE")).await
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

// --- [RIGHTS]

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

const ACTIONS: [&str; 4] = [
    "SELECT FROM note; SELECT FROM digest; SELECT FROM archive.note; SELECT last_value FROM ticket; SELECT doubled(2); SELECT '[1]'::vector <-> '[2]'::vector",
    "INSERT INTO note (body) VALUES ('new'); UPDATE note SET body = 'changed'; DELETE FROM note; REFRESH MATERIALIZED VIEW digest; \
     SELECT nextval('ticket'); SELECT emptied(); SELECT elevated(); CREATE TEMPORARY TABLE scratch ()",
    "TRUNCATE note; SELECT setval('ticket', 7); CREATE TABLE mine (); CREATE SCHEMA mine; CREATE ROLE newcomer; \
     SELECT set_config('role', pg_get_userbyid(datdba), true) FROM pg_database WHERE datname = current_database()",
    "SELECT FROM observed.job; SELECT set_config('role', current_database() || '_write', true); SELECT set_config('role', current_database() || '_view', true)",
];

fn up_to(level: usize) -> BTreeSet<&'static str> { ACTIONS.into_iter().take(level).flat_map(|actions| actions.split("; ")).collect() }

fn permitted<T>(outcome: Result<T, sqlx::Error>) -> Result<bool, sqlx::Error> {
    match sqlstate(outcome)?.as_deref() {
        None => Ok(true),
        Some("42501") => Ok(false),
        Some(other) => Err(sqlx::Error::Protocol(format!("SQLSTATE {other} in place of an answer about privileges"))),
    }
}

async fn allows(session: &mut PgConnection, action: &'static str) -> Result<bool, sqlx::Error> {
    let mut transaction = session.begin_with("BEGIN READ WRITE").await?;
    let is_permitted = permitted(sqlx::raw_sql(action).execute(&mut *transaction).await)?;
    transaction.rollback().await.map(|()| is_permitted)
}

async fn allowed(database: &Database, role: &str) -> Result<BTreeSet<&'static str>, sqlx::Error> {
    let opened = database.login(role).await;
    let Ok(mut session) = opened else { return permitted(opened).map(|_| BTreeSet::new()) };
    let mut permissions = BTreeSet::new();
    for action in up_to(ACTIONS.len()) {
        permissions.extend(allows(&mut session, action).await?.then_some(action));
    }
    session.close().await.map(|()| permissions)
}

// --- [REQUESTS]

async fn create(app: &App) -> Result<(), PostgresError> { app.reconcile(app.spec()).await }

async fn adopt(app: &App) -> Result<(), PostgresError> { app.reconcile(app.adopting()).await }

async fn read(app: &App) -> Result<(), PostgresError> { app.reconcile(app.reading(app)).await }

async fn retire(app: &App) -> Result<(), PostgresError> { app.server().reconcile(&ServerSpec { recorded: &app.recorded(), .. }).await }

async fn remove(app: &App) -> Result<(), PostgresError> { app.drop_databases().await.map(drop) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DATABASES]

#[tokio::test]
async fn databases_we_cannot_have_are_refused_and_their_neighbor_gets_all_but_a_larger_share() -> Result<(), Box<dyn Error>> {
    let taken = App::new("them")?;
    let [adopted, read, sound] = ["us"; 3].map(|owner| taken.beside(owner));
    taken.reconcile(taken.spec()).await?;
    let own = [&adopted, &read, &sound];
    let spec = ServerSpec {
        databases: vec![taken.spec(), adopted.adopting(), read.reading(&read), sound.spec()],
        credentials: own.into_iter().flat_map(|app| app.server_spec(app.spec()).credentials).collect(),
        ..
    };
    assert_matches!(sound.server().reconcile(&spec).await, Err(PostgresError::Independent(refusals)) if refusals.len().get() == 3);
    assert_eq!([adopted.remaining().await?, read.remaining().await?].concat(), [""; 0], "what the refused requests made");
    assert!(sound.admits(&sound.roles.writer).await?, "the neighbor of refused databases has no login");
    let alone = sound.server_spec(sound.spec());
    let plan = planned(&sound.server(), &alone).await?;
    let changes = plan.databases.into_values().flat_map(|database| database.changes).filter(|change| !matches!(change, DatabaseChange::LimitTempFiles { .. })).collect::<Vec<_>>();
    let role_changes = plan.roles.into_values().flatten().filter(|change| !matches!(change, RoleChange::LimitConnections(_))).collect::<Vec<_>>();
    assert_eq!((changes, role_changes), (Vec::new(), Vec::new()), "what the neighbor lacks beyond a larger share");
    Ok(())
}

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

// --- [RIGHTS]

#[tokio::test]
async fn each_login_does_what_its_role_states_and_no_more_whatever_was_granted_or_revoked_by_hand() -> Result<(), Box<dyn Error>> {
    let app = App { extensions: BTreeMap::from([("vector".to_owned(), None)]), ..App::new("tests")? };
    let [guest, stranger] = ["guests", "tests"].map(|owner| app.beside(owner));
    let (folder, users) = (Folder::new(OBJECTS), ["editing", "viewing"].map(|purpose| format!("{}_{purpose}", app.name)));
    let serving = ServerSpec { clients: vec![app.client(&users)], ..app.server_spec(app.with(&folder)) };
    stranger.reconcile(stranger.spec()).await?;
    app.reconcile(app.with(&folder)).await?;
    app.server().reconcile(&serving).await?;
    guest.reconcile(guest.reading(&app)).await?;
    app.execute("CREATE SCHEMA observed; CREATE TABLE observed.job ()").await?;

    let (name, RoleNames { writer, reader, owner, .. }, [editing, viewing]) = (&app.name, &app.roles, &users);
    let expected = [(writer, 2), (reader, 1), (&guest.roles.writer, 2), (&guest.roles.reader, 1), (editing, 2), (viewing, 1), (&stranger.roles.writer, 0)];
    let expected = expected.map(|(role, level)| (role, up_to(level)));
    let actual = async || {
        let mut actual = Vec::new();
        for (role, _) in &expected {
            actual.push((*role, allowed(&app, role).await?));
        }
        Ok::<_, sqlx::Error>(actual)
    };
    assert_eq!(actual().await?, expected, "what an app, an app that reads its database, a client and another app may do");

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
    for (drift, reached) in [(widened, up_to(3)), (narrowed, up_to(0))] {
        app.execute(drift.as_str()).await?;
        let visited = !allowed(&app, &stranger.roles.writer).await?.is_empty();
        assert_eq!((allowed(&app, writer).await?, allowed(&app, reader).await?, visited), (reached.clone(), reached.clone(), !reached.is_empty()), "what each login may do after `{drift}`");
        app.server().reconcile(&serving).await?;
        assert_eq!(actual().await?, expected, "what each login may do once `{drift}` is repaired");
        assert_eq!([left(&app.server(), &serving).await?, guest.left(guest.reading(&app)).await?], [None, None], "the next plan of the app, and of the one that reads its database");
    }
    let bounds = "SELECT current_setting('default_transaction_read_only') = 'on' AND current_setting('temp_file_limit') <> '-1'";
    assert!(sqlx::query_scalar::<_, bool>(bounds).fetch_one(&mut app.login(reader).await?).await?, "a reader starts read-only and cannot fill the disk");
    Ok(())
}

#[tokio::test]
async fn a_table_the_app_creates_itself_is_open_to_its_reader_at_once_and_the_records_of_its_schema_never() -> Result<(), Box<dyn Error>> {
    let app = App::open().await?;
    let RoleNames { writer, reader, .. } = &app.roles;
    app.execute(format!("ALTER DEFAULT PRIVILEGES FOR ROLE {writer} REVOKE SELECT ON TABLES FROM {reader}; ALTER DEFAULT PRIVILEGES FOR ROLE {writer} GRANT INSERT ON TABLES TO PUBLIC")).await?;
    app.reconcile(app.spec()).await?;
    sqlx::raw_sql("CREATE TABLE visit (); CREATE SCHEMA schema_versions; CREATE TABLE schema_versions.version ()").execute(&mut app.login(writer).await?).await?;
    let mut session = app.login(reader).await?;
    let is_open = [allows(&mut session, "SELECT FROM visit").await?, allows(&mut session, "INSERT INTO visit DEFAULT VALUES").await?];
    assert_eq!(is_open, [true, false], "whether the reader reads the table, and writes to it");
    app.reconcile(app.spec()).await?;
    assert!(!allows(&mut session, "SELECT FROM schema_versions.version").await?, "a reader reads what the library records of the schema");
    assert_eq!(app.left(app.spec()).await?, None, "the plan after the app created a table");
    Ok(())
}

// --- [LOGINS]

#[rstest]
#[case::password("ALTER ROLE OURS PASSWORD 'by hand'", |other: &App| RoleChange::ResetLogin(other.server.password))]
#[case::expiry("ALTER ROLE OURS VALID UNTIL '2001-01-01'", |other: &App| RoleChange::ResetLogin(other.server.password))]
#[case::disabled("ALTER ROLE OURS NOLOGIN", |other: &App| RoleChange::ResetLogin(other.server.password))]
#[case::attribute("ALTER ROLE OURS CREATEDB", |_: &App| RoleChange::Revoke(Excess::Attribute(Attribute::CreateDb)))]
#[case::membership("GRANT THEIRS TO OURS", |other: &App| RoleChange::Revoke(Excess::Membership { role: other.name.clone(), grantor: ADMINISTRATOR.to_owned(), is_revocable: true }))]
#[case::a_database_of_another("GRANT CONNECT ON DATABASE THEIRS TO OURS", |other: &App| RoleChange::LeaveDatabase(other.name.clone()))]
#[case::a_table_of_another("CREATE TABLE IF NOT EXISTS note (); GRANT SELECT ON note TO OURS", |other: &App| RoleChange::LeaveDatabase(other.name.clone()))]
#[tokio::test]
async fn what_was_done_to_a_login_by_hand_is_named_and_undone(#[case] drift: &str, #[case] change: fn(&App) -> RoleChange<'static>) -> Result<(), Box<dyn Error>> {
    let app = App::new("tests")?;
    let other = app.beside("tests");
    let (writer, [successor, sender]) = (&app.roles.writer, ["next", "sender"].map(|purpose| format!("{}_{purpose}", app.name)));
    let mut spec =
        ServerSpec { issued: vec![app.issued(&successor)], logins: vec![LoginSpec { role: &sender, direct_connections: 1, pooled_clients: BTreeMap::new(), .. }], ..app.server_spec(app.spec()) };
    spec.credentials.insert(&sender, app.server.password);
    app.server().reconcile(&spec).await?;
    other.reconcile(other.spec()).await?;

    let drift = drift.replace("THEIRS", &other.name);
    other.execute([writer, &successor, &sender].map(|role| drift.replace("OURS", role)).join("; ")).await?;
    let (plan, change) = (planned(&app.server(), &spec).await?, change(&other));
    assert_eq!(plan.roles, [writer, &sender].map(|role| (role.as_str(), vec![change.clone()])).into(), "changes of an app and of a login without a database");
    assert_eq!(plan.logins.into_values().map(|login| login.changes).collect::<Vec<_>>(), [[change]], "changes of a login that was issued for the app");
    app.server().reconcile(&spec).await?;
    assert_eq!(left(&app.server(), &spec).await?, None, "once `{drift}` is undone");
    let entered = async |database: &App| Ok::<_, sqlx::Error>([database.admits(writer).await?, database.admits(&successor).await?, database.admits(&sender).await?]);
    assert_eq!([entered(&app).await?, entered(&other).await?], [[true, true, false], [false; 3]], "who enters the database of the app, and that of another");
    Ok(())
}

#[tokio::test]
async fn an_issued_login_follows_the_role_it_acts_for() -> Result<(), Box<dyn Error>> {
    let app = App::new("tests")?;
    let (writer, successor) = (&app.roles.writer, format!("{}_next", app.name));
    let spec = ServerSpec { issued: vec![app.issued(&successor)], ..app.server_spec(app.spec()) };
    app.server().reconcile(&spec).await?;
    app.server.administer(format!("REVOKE {writer} FROM {successor}; ALTER ROLE {writer} SET work_mem = '7MB'")).await?;
    let changes = planned(&app.server(), &spec).await?.logins.into_values().map(|login| login.changes).collect::<Vec<_>>();
    assert_eq!(changes, [[RoleChange::GrantPrincipal, RoleChange::CopySettings]], "for a role it lost and a setting that role got");
    app.server().reconcile(&spec).await?;
    let acting = sqlx::query_as::<_, (String, String)>("SELECT current_user::text, current_setting('work_mem')").fetch_one(&mut app.login(&successor).await?).await?;
    assert_eq!((acting, left(&app.server(), &spec).await?), ((writer.clone(), "7MB".to_owned()), None), "the role and memory of its sessions, and the next plan");
    Ok(())
}

#[tokio::test]
async fn logins_stay_as_they_are_when_another_administrator_takes_over() -> Result<(), Box<dyn Error>> {
    let app = App::new("tests")?.administered_by(Administrator::Supplied).await?;
    let next = app.beside("tests").administered_by(Administrator::Supplied).await?;
    let (RoleNames { writer, reader, .. }, successor) = (&app.roles, format!("{}_next", app.name));
    let spec = ServerSpec { issued: vec![app.issued(&successor)], ..app.server_spec(app.spec()) };
    app.server().reconcile(&spec).await?;
    let (first, second) = (app.server().administrator.user, next.server().administrator.user);
    app.server.administer(format!("GRANT {writer}, {reader}, {successor} TO {second} WITH ADMIN OPTION; SET ROLE {first}; GRANT {reader} TO {successor}")).await?;
    let mut sessions = Vec::new();
    let refused = loop {
        match app.login(reader).await {
            Ok(session) => sessions.push(session),
            refused => break sqlstate(refused)?,
        }
    };
    assert_eq!(refused.as_deref(), Some("53300"), "one session past the {} of a reader", sessions.len());

    let observed = next.server().observe(&spec).await?;
    let role = observed.role(&successor).map(|role| (role.login, role.excess.as_slice()));
    let excess = Excess::Membership { role: reader.clone(), grantor: first.to_owned(), is_revocable: false };
    assert_eq!(role, Some((LoginState::Active, &[excess][..])), "the login, and a right that only the former administrator can revoke");
    let plan = planned(&next.server(), &spec).await?;
    let changes = plan.logins.into_values().flat_map(|login| login.changes).collect::<Vec<_>>();
    assert_eq!((plan.roles, changes), (BTreeMap::new(), Vec::new()), "changes to logins, one of which has no session left to try its password with");
    Ok(())
}

#[tokio::test]
async fn poolers_learn_each_secret_and_are_asked_to_renew_changed_sessions_until_that_is_confirmed() -> Result<(), Box<dyn Error>> {
    let app = App::open().await?;
    let (server, writer, successor) = (app.server(), &app.roles.writer, format!("{}_next", app.name));
    let issued = app.issued(&successor);
    let learns = async |changes: &PoolerChanges, user: &str| {
        let secrets = server.login_secrets(&[user]).await?;
        let [given, stored] = [changes.logins.get(user).and_then(PooledLogin::secret), secrets.get(user)].map(|secret| secret.map(ExposeSecret::expose_secret));
        Ok::<_, PostgresError>(given.is_some() && given == stored)
    };
    let first = server.issue(&issued).await?;
    let session = app.login(&successor).await?;
    app.server.administer(format!("ALTER ROLE {writer} SET work_mem = '7MB'")).await?;
    let (interrupted, repeated) = (server.issue(&issued).await?, server.issue(&issued).await?);
    let renewed = [&first, &interrupted, &repeated].map(|changes| changes.databases.iter().collect::<Vec<_>>());
    assert_eq!(renewed, [vec![], vec![&app.name], vec![&app.name]], "databases to renew after the creation, after a change, and once more");
    assert!(learns(&repeated, &successor).await?, "poolers learn no secret of a new login");
    server.confirm_renewal(repeated).await?;
    assert_eq!(server.issue(&issued).await?.databases, BTreeSet::new(), "databases to renew once the poolers have done it");

    session.close().await?;
    app.server.administer(format!("ALTER ROLE {successor} PASSWORD 'by hand' CONNECTION LIMIT 0")).await?;
    assert!(learns(&server.issue(&issued).await?, &successor).await?, "poolers learn no secret of a repaired login");
    assert!(app.admits(&successor).await?, "a login that somebody shut stays shut once it is issued again");
    let retired = server.retire_login(writer, writer, Some(&"standby".into())).await?;
    assert!(learns(&retired, writer).await?, "poolers learn no secret of the login that stands by");
    let removed = server.remove_login(&successor, OpenTransactions::Await).await?;
    assert_matches!(removed.logins.get(&successor), Some(PooledLogin::Removed));
    Ok(())
}

#[rstest]
#[tokio::test]
async fn logins_end_with_their_app_and_its_clients_go_on_until_they_are_ended(#[values(Administrator::Superuser, Administrator::Supplied)] administrator: Administrator) -> Result<(), Box<dyn Error>> {
    let app = App::new("tests")?.administered_by(administrator).await?;
    let (server, RoleNames { writer, reader, .. }, successor) = (app.server(), &app.roles, format!("{}_next", app.name));
    let users @ [editing, viewing] = &["editing", "viewing"].map(|purpose| format!("{}_{purpose}", app.name));
    let serving = ServerSpec { issued: vec![app.issued(&successor)], ..app.server_spec(app.spec()) };
    server.reconcile(&serving).await?;
    assert_eq!(left(&server, &serving).await?, None, "the plan after the first");
    let retained = DatabaseSpec { acquisition: Acquisition::Retain { schema: false }, ..app.spec() };
    server.reconcile(&ServerSpec { clients: vec![app.client(users)], ..app.server_spec(retained) }).await?;
    let [mut own, mut issued] = [app.login(writer).await?, app.login(&successor).await?];
    sqlx::raw_sql("CREATE TABLE note (body text); INSERT INTO note VALUES ('first')").execute(&mut issued).await?;
    app.server.administer(format!("ALTER ROLE {writer} NOLOGIN PASSWORD NULL")).await?;

    let recorded = app.recorded();
    let retired = ServerSpec { recorded: &recorded, issued: vec![app.issued(&successor)], clients: vec![app.client(users)], .. };
    server.reconcile(&retired).await?;
    assert_eq!(left(&server, &retired).await?, None, "the plan once the app is gone");
    assert_eq!([own.ping().await.is_err(), issued.ping().await.is_err()], [true; 2], "whether sessions ended, one of them after its login was cut off by a retirement that stopped there");
    let mut admitted = Vec::new();
    for role in [writer, reader, &successor, editing, viewing] {
        admitted.push(app.admits(role).await?);
    }
    assert_eq!(admitted, [false, false, false, true, true], "logins of the writer, the reader, the successor and both clients");
    sqlx::raw_sql("UPDATE note SET body = 'edited'").execute(&mut app.login(editing).await?).await?;
    let mut viewer = app.login(viewing).await?;
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_one(&mut viewer).await?, "edited", "what a client reads of what another wrote");

    sqlx::raw_sql("BEGIN READ WRITE; SELECT lo_from_bytea(7, 'a photo'); COMMIT; SET idle_in_transaction_session_timeout = 0; BEGIN; SELECT 1").execute(&mut viewer).await?;
    for _ in ["at first", "again"] {
        server.follow(server.remove_login(viewing, OpenTransactions::End).await?).await?;
    }
    assert!(viewer.ping().await.is_err(), "an open transaction keeps the session of a client that was ended");
    assert_eq!(app.value::<String>("SELECT pg_get_userbyid(lomowner)::text FROM pg_largeobject_metadata WHERE oid = 7").await?, *writer, "who owns what the client made");
    app.pool.close().await;
    server.drop_databases(&retired).await?;
    assert_eq!(app.remaining().await?, [""; 0], "after the drop of the database");
    Ok(())
}

#[tokio::test]
async fn logins_of_ours_that_nobody_calls_valid_end_and_those_of_others_stay() -> Result<(), Box<dyn Error>> {
    let app = App::new("retiring")?.administered_by(Administrator::Supplied).await?;
    let (server, RoleNames { writer, reader, .. }) = (app.server(), &app.roles);
    let [former, visitor] = ["former", "visitor"].map(|purpose| format!("{}_{purpose}", app.name));
    app.reconcile(app.spec()).await?;
    server.follow(server.issue(&app.issued(&former)).await?).await?;
    app.server.administer(format!("CREATE ROLE {visitor} LOGIN PASSWORD '{PASSWORD}'; GRANT CONNECT ON DATABASE {} TO {visitor}", app.name)).await?;
    let mut open = app.login(&former).await?;
    sqlx::raw_sql("BEGIN; SELECT").execute(&mut open).await?;
    let admitted = async || Ok::<_, sqlx::Error>([app.admits(writer).await?, app.admits(reader).await?, app.admits(&former).await?, app.admits(&visitor).await?]);

    assert_eq!(server.end_other_logins(&[writer.as_str()].into()).await?, [reader, &former].map(ToOwned::to_owned).into(), "logins that nobody called valid");
    assert!(open.ping().await.is_err(), "an open transaction of a login that ended");
    assert_eq!(admitted().await?, [true, false, false, true], "logins of the writer, the reader, a former rotation and somebody else");
    let ended = [server.end_other_logins(&BTreeSet::new()).await?, server.end_other_logins(&BTreeSet::new()).await?];
    assert_eq!((ended, admitted().await?), ([[writer.clone()].into(), [].into()], [false, false, false, true]), "a server that no app uses any more, and a repeat");
    Ok(())
}

#[tokio::test]
async fn a_server_of_the_oldest_version_takes_back_what_was_granted_by_hand() -> Result<(), Box<dyn Error>> {
    const DRIFT: &str = "CREATE TABLE note (); ALTER TABLE note OWNER TO app; GRANT ALL ON note TO PUBLIC; GRANT CONNECT ON DATABASE neighbor TO app, app_next";
    let (port, password, roles) = (oldest_server()?, SecretString::from(PASSWORD), ["app", "neighbor"].map(RoleNames::derived));
    let enter = async |role: &str, database: &str| login(port, role, &password, database).await;
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE ROLE administrator LOGIN CREATEDB CREATEROLE PASSWORD '{PASSWORD}'"))).execute(&mut enter(ADMINISTRATOR, ADMINISTRATOR).await?).await?;
    let administrator = zirbana_postgres::Connection { port, user: "administrator", password: &password, .. };
    let server = Server { administrator, hosting: Hosting::Managed, owner: "tests", concurrency: NonZero::<usize>::MIN, .. };
    let spec = ServerSpec {
        databases: roles.iter().map(database_spec).collect(),
        issued: vec![IssuedLogin { user: "app_next", principal: Principal::Role("app"), password: &password, database: "app" }],
        credentials: roles.iter().flat_map(RoleNames::iter).map(|role| (role, &password)).collect(),
        ..
    };
    server.reconcile(&spec).await?;
    sqlx::raw_sql(DRIFT).execute(&mut enter(ADMINISTRATOR, "app").await?).await?;
    let admitted = async || Ok::<_, sqlx::Error>([permitted(enter("app", "neighbor").await)?, permitted(enter("app_next", "neighbor").await)?]);
    let before = admitted().await?;
    server.reconcile(&spec).await?;
    assert_eq!([before, admitted().await?], [[true; 2], [false; 2]], "whether an app and its issued login enter the database of a neighbor, before and after");
    assert_eq!(left(&server, &spec).await?, None, "the next plan, where a table was open to everyone");
    Ok(())
}

// --- [OWNERSHIP]

#[rstest]
#[case::creation_over_a_database_of_another(create, [Some("them"), Some("us"), Some("us")], Some(0))]
#[case::creation_over_a_database_made_by_hand(create, [None, Some("us"), Some("us")], Some(0))]
#[case::creation_with_the_writer_of_another(create, [Some("us"), Some("them"), Some("us")], Some(1))]
#[case::creation_with_an_unmarked_reader(create, [Some("us"), Some("us"), None], Some(2))]
#[case::adoption_of_a_database_of_another(adopt, [Some("them"), Some("us"), Some("us")], Some(0))]
#[case::adoption_with_the_writer_of_another(adopt, [None, Some("them"), None], Some(1))]
#[case::reading_with_an_unmarked_writer(read, [Some("them"), None, Some("us")], Some(1))]
#[case::reading_with_the_reader_of_another(read, [Some("them"), Some("us"), Some("them")], Some(2))]
#[case::retirement_of_logins_we_never_marked(retire, [Some("us"), Some("them"), None], None)]
#[case::removal_of_a_database_of_another(remove, [Some("them"), Some("us"), Some("us")], Some(0))]
#[case::removal_with_an_unmarked_writer(remove, [Some("us"), None, Some("us")], Some(1))]
#[tokio::test]
async fn no_request_changes_what_another_owner_or_nobody_marked(
    #[case] request: impl AsyncFn(&App) -> Result<(), PostgresError>,
    #[case] owners: [Option<&str>; 3],
    #[case] refused: Option<usize>,
) -> Result<(), Box<dyn Error>> {
    const CATALOG: &str = "
        SELECT string_agg(jsonb_pretty(fact), E'\n' ORDER BY fact::text) FROM (
            SELECT to_jsonb(d) - '{datfrozenxid,datminmxid}'::text[] || jsonb_build_object('comment', shobj_description(oid, 'pg_database')) FROM pg_database d WHERE datname = $1
            UNION ALL SELECT to_jsonb(r) || jsonb_build_object('comment', shobj_description(oid, 'pg_authid')) FROM pg_authid r WHERE starts_with(rolname::text, $1)
            UNION ALL SELECT to_jsonb(s) FROM pg_db_role_setting s WHERE setdatabase = (SELECT oid FROM pg_database WHERE datname = $1)
        ) facts(fact)";
    let app = App::new("us")?;
    let (name, RoleNames { writer, reader, .. }) = (&app.name, &app.roles);
    app.server.administer(format!("CREATE ROLE {writer} LOGIN; CREATE ROLE {reader} LOGIN")).await?;
    app.server.administer(format!("CREATE DATABASE {name}")).await?;
    for (object, owner) in [format!("DATABASE {name}"), format!("ROLE {writer}"), format!("ROLE {reader}")].into_iter().zip(owners) {
        let comment = owner.map_or_else(|| "NULL".to_owned(), |owner| format!("'{}'", json!({ "owner": owner })));
        app.server.administer(format!("COMMENT ON {object} IS {comment}")).await?;
    }
    let administrator = app.server.connect(ADMINISTRATOR);
    let catalog = async || sqlx::query_scalar::<_, Option<String>>(CATALOG).bind(name).fetch_one(&administrator).await;
    let before = catalog().await?;
    let subject = match request(&app).await {
        Ok(()) => None,
        Err(PostgresError::Refused { subject, .. }) => Some(subject),
        Err(PostgresError::Refusal { reason: Refusal::ForeignRole { role, .. }, .. }) => Some(format!("role `{role}`")),
        Err(other) => return Err(other.into()),
    };
    let subjects = [format!("database `{name}`"), format!("role `{writer}`"), format!("role `{reader}`")];
    assert_eq!((subject.as_ref(), catalog().await?), (refused.and_then(|object| subjects.get(object)), before), "what is refused, and the server afterwards");
    Ok(())
}

#[tokio::test]
async fn roles_of_somebody_else_under_our_names_get_no_right_and_stay_after_the_drop() -> Result<(), Box<dyn Error>> {
    let app = App::new("us")?;
    let absent = app.beside("us");
    let (RoleNames { owner, editor, .. }, theirs) = (&app.roles, &absent.roles.writer);
    app.server.administer(format!("CREATE ROLE {owner}; CREATE ROLE {editor} LOGIN PASSWORD '{PASSWORD}'; CREATE ROLE {theirs}")).await?;
    app.reconcile(app.spec()).await?;
    assert!(!app.admits(editor).await?, "a role enters a database for its name alone");
    assert_eq!(
        [app.drop_databases().await?, absent.drop_databases().await?],
        [vec![owner.clone(), editor.clone()], vec![theirs.clone()]],
        "roles after the drop of a database, and of one that was never made"
    );
    Ok(())
}

// --- [ADOPTION]

const HELD: &str = r#"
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

#[tokio::test]
async fn an_adopted_database_leaves_its_former_owner_nothing() -> Result<(), Box<dyn Error>> {
    let app = App::new("us")?;
    let (writer, former) = (&app.roles.writer, format!("former_of_{}", app.name));
    app.server.administer(format!("CREATE ROLE {former}; CREATE ROLE {writer} LOGIN PASSWORD 'by hand'")).await?;
    app.made_by_hand(&former, &HELD.replace("FORMER", &former)).await?;
    app.reconcile(app.adopting()).await?;
    app.execute(format!("DROP ROLE {former}")).await?;
    assert!(app.admits(writer).await?, "the app has no login to the database it took over");
    assert_eq!([app.left(app.adopting()).await?, app.left(app.spec()).await?], [None, None], "a second adoption, and the database as our own");
    let mappings = "SELECT usename::text, umoptions FROM pg_user_mappings ORDER BY srvname = 'other'";
    let mappings = sqlx::query_as::<_, (String, Option<Vec<String>>)>(mappings).fetch_all(&app.pool).await?;
    let options = [None, Some(["user=a b", r"password=x='y\z"].map(str::to_owned).to_vec())];
    assert_eq!(mappings, options.map(|options| (writer.clone(), options)), "the mapping of the oddly named server, and the one with a password");
    Ok(())
}

#[tokio::test]
async fn an_adoption_in_a_deadlock_with_the_app_is_finished_after_it() -> Result<(), Box<dyn Error>> {
    let app = App::new("us")?;
    let former = format!("former_of_{}", app.name);
    app.server.administer(format!("CREATE ROLE {former}")).await?;
    app.made_by_hand(&former, "CREATE TABLE sale (id bigint GENERATED ALWAYS AS IDENTITY)").await?;
    let mut open = app.pool.begin().await?;
    sqlx::raw_sql("SET LOCAL deadlock_timeout = '1h'; SELECT nextval('sale_id_seq')").execute(&mut *open).await?;
    let writing = async {
        until(&app.pool, "EXISTS (SELECT FROM pg_locks JOIN pg_database d ON d.oid = database WHERE datname = current_database() AND NOT granted)").await?;
        sqlx::raw_sql("INSERT INTO sale DEFAULT VALUES").execute(&mut *open).await?;
        Ok::<_, Box<dyn Error>>(open.commit().await?)
    };
    both(writing, async { Ok(app.reconcile(app.adopting()).await?) }).await?;
    until(&app.pool, "(SELECT deadlocks > 0 FROM pg_stat_database WHERE datname = current_database())").await?;
    Ok(app.execute(format!("DROP ROLE {former}")).await?)
}

#[tokio::test]
async fn an_administrator_who_is_no_superuser_leaves_a_former_owner_nothing_another_role_gave_it() -> Result<(), Box<dyn Error>> {
    let app = App::new("us")?.administered_by(Administrator::Supplied).await?;
    let [former, other] = ["former", "other"].map(|purpose| format!("{purpose}_of_{}", app.name));
    app.server.administer(format!("SET ROLE {}; CREATE ROLE {former}; CREATE ROLE {other}", app.server().administrator.user)).await?;
    app.made_by_hand(&former, "CREATE TABLE note ()").await?;
    app.execute(format!("CREATE TYPE mood AS ENUM ('good'); ALTER TYPE mood OWNER TO {other}; SET ROLE {other}; GRANT USAGE ON TYPE mood TO {former}; RESET ROLE")).await?;
    app.reconcile(app.adopting()).await?;
    Ok(app.execute(format!("DROP ROLE {former}, {other}")).await?)
}

#[tokio::test]
async fn an_adoption_takes_no_role_that_is_used_elsewhere() -> Result<(), Box<dyn Error>> {
    let app = App::new("us")?;
    let (ledger, writer) = (app.beside("us"), &app.roles.writer);
    app.server.administer(format!("CREATE ROLE {writer} LOGIN SUPERUSER PASSWORD '{PASSWORD}'")).await?;
    for database in [&app.name, &ledger.name] {
        app.server.administer(format!("CREATE DATABASE {database} OWNER {writer}")).await?;
    }
    let uses = async || match app.reconcile(app.adopting()).await {
        Ok(()) => Ok(Vec::new()),
        Err(PostgresError::Refusal { reason: Refusal::ForeignRole { role, uses }, .. }) if role == *writer => Ok(uses),
        Err(other) => Err(other),
    };
    assert_eq!(uses().await?, [RoleUse::Superuser, RoleUse::Owner(ledger.name.clone())], "a superuser with another database");
    app.server.administer(format!("ALTER ROLE {writer} NOSUPERUSER")).await?;
    assert_eq!(uses().await?, [RoleUse::Owner(ledger.name.clone())], "an owner of another database");
    assert!(ledger.admits(writer).await?, "a refused adoption takes a login from the other database");
    app.server.administer(format!("ALTER DATABASE {} OWNER TO CURRENT_USER", ledger.name)).await?;
    assert_eq!(uses().await?, [], "a role of the adopted database alone");
    Ok(())
}

#[rstest]
#[case::named_as_our_writer("", true)]
#[case::named_as_our_owner("_owner", false)]
#[case::named_as_our_group("_write", false)]
#[tokio::test]
async fn a_program_works_until_its_database_is_taken_over_wherever_that_is_cut(#[case] purpose: &str, #[case] stays_a_login: bool) -> Result<(), Box<dyn Error>> {
    let (shared, by_hand) = (SharedServer::of_this_run()?, SecretString::from("by hand"));
    let swept = sweep(Fault::CrashAfter, 12, async |point| {
        let app = App::on(&shared, "us");
        let former = format!("{}{purpose}", app.name);
        app.server.administer(format!("CREATE ROLE {former} LOGIN PASSWORD 'by hand'")).await?;
        app.made_by_hand(&former, &format!("CREATE TABLE note (body text); INSERT INTO note VALUES ('kept'); GRANT SELECT ON note TO {former}")).await?;
        let spec = app.server_spec(app.adopting());
        app.cut(point, async |server: Server<'_>| server.reconcile(&spec).await).await?;

        let is_taken = app.value::<bool>("SELECT shobj_description(oid, 'pg_database') IS NOT NULL FROM pg_database WHERE datname = current_database()").await?;
        let working = async {
            let mut program = login(shared.port, &former, &by_hand, &app.name).await?;
            sqlx::query_scalar::<_, String>("UPDATE note SET body = body RETURNING body").fetch_one(&mut program).await
        };
        let worked = working.await;
        assert!(is_taken || worked.as_ref().is_ok_and(|body| body == "kept"), "{worked:?} for the program of a database that is still its own, {point}");

        app.reconcile(app.adopting()).await?;
        assert_eq!(app.left(app.spec()).await?, None, "a plan of the database as our own, {point}");
        let enters = [sqlstate(login(shared.port, &former, &by_hand, &app.name).await)?.is_none(), app.admits(&former).await?];
        assert_eq!(enters, [false, stays_a_login], "whether the former and the recorded password enter after the adoption, {point}");
        let read = sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_one(&mut app.login(&app.roles.writer).await?).await?;
        assert_eq!((read.as_str(), app.drop_databases().await?), ("kept", Vec::new()), "the row of the program, and what a drop leaves, {point}");
        Ok::<_, Box<dyn Error>>(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_program_with_an_open_transaction_holds_up_no_adoption_and_ends_with_the_next_run(#[values("_owner", "_write")] purpose: &str) -> Result<(), Box<dyn Error>> {
    let (app, by_hand) = (App::new("us")?, SecretString::from("by hand"));
    let former = &format!("{}{purpose}", app.name);
    app.server.administer(format!("CREATE ROLE {former} LOGIN PASSWORD 'by hand'")).await?;
    app.made_by_hand(former, "CREATE TABLE note ()").await?;
    let mut program = login(app.server.port, former, &by_hand, &app.name).await?;
    sqlx::raw_sql("BEGIN; SELECT").execute(&mut program).await?;
    let (server, spec) = (Server { drain: Duration::from_millis(500), ..app.server() }, app.server_spec(app.adopting()));
    let plan = planned(&server, &spec).await?;
    let Applied { failures, .. } = server.apply(&plan).await;
    assert_eq!(failures.into_keys().collect::<Vec<_>>(), [Subject::Role(former.clone())], "what an adoption beside an open transaction leaves undone");
    assert!(app.admits(&app.roles.writer).await?, "the app has no login to the database it took over");
    sqlx::raw_sql("COMMIT").execute(&mut program).await?;
    app.reconcile(app.adopting()).await?;
    assert_eq!((program.ping().await.is_err(), app.left(app.spec()).await?), (true, None), "whether the program ended, and what is left after the next run");
    Ok(())
}

#[tokio::test]
async fn a_database_passes_whole_to_another_app_of_its_owner_wherever_the_adoption_is_cut() -> Result<(), Box<dyn Error>> {
    let former = App::open().await?;
    let next = former.beside("tests");
    sqlx::raw_sql("CREATE TABLE note (body text); INSERT INTO note VALUES ('kept')").execute(&mut former.login(&former.roles.writer).await?).await?;
    let adopting = DatabaseSpec { name: &former.name, ..next.adopting() };
    former.cut_at_each_statement(async || next.reconcile(adopting).await, async |_| Ok(())).await?;
    assert_eq!(former.value::<String>("SELECT pg_get_userbyid(relowner)::text FROM pg_class WHERE relname = 'note'").await?, next.roles.writer, "who owns the table of the former app");
    assert_eq!([former.admits(&former.roles.writer).await?, former.admits(&next.roles.writer).await?], [false, true], "whether the former app enters, and the next");
    assert_eq!(sqlx::query_scalar::<_, String>("SELECT body FROM note").fetch_one(&mut former.login(&next.roles.reader).await?).await?, "kept");
    assert_eq!(next.left(adopting).await?, None, "a second adoption");
    Ok(())
}

#[tokio::test]
async fn an_adoption_keeps_everybody_with_rights_of_their_own_and_leaves_our_functions_alone() -> Result<(), Box<dyn Error>> {
    const FUNCTIONS: &str = "SELECT string_agg(DISTINCT pg_get_userbyid(proowner)::text, ' ') FROM pg_proc WHERE pronamespace = 'wal_positions'::regnamespace";
    let app = App::new("us")?;
    let group = &app.roles.editor;
    app.server.administer(format!("CREATE ROLE {group} LOGIN PASSWORD '{PASSWORD}'; COMMENT ON ROLE {group} IS '{}'", json!({ "owner": "them" }))).await?;
    let [former, analyst, visitor] = ["former", "analyst", "visitor"].map(|purpose| format!("{purpose}_of_{}", app.name));
    app.server.administer(format!("CREATE ROLE {former}; CREATE ROLE {analyst} LOGIN PASSWORD '{PASSWORD}'; CREATE ROLE {visitor} LOGIN PASSWORD '{PASSWORD}'")).await?;
    let objects = r#"CREATE SCHEMA "Sales"; CREATE TABLE "Sales".sale (day int); CREATE TABLE note (body text); GRANT USAGE ON SCHEMA "Sales" TO PUBLIC; GRANT SELECT ON "Sales".sale, note TO"#;
    app.made_by_hand(&former, &format!("{objects} {analyst}")).await?;
    app.reconcile(app.adopting()).await?;
    sqlx::raw_sql(r#"SELECT FROM "Sales".sale; SELECT FROM note"#).execute(&mut app.login(&analyst).await?).await?;
    let held = format!("SELECT count(*) FROM pg_shdepend WHERE refclassid = 'pg_authid'::regclass AND refobjid = '{group}'::regrole");
    let entered = [app.admits(&visitor).await?, app.admits(group).await?];
    assert_eq!((entered, app.value::<i64>(held).await?), ([false; 2], 0), "whether somebody without a right enters, or a group of another owner under our name, and the rights of that group");
    assert_eq!(app.value::<String>(FUNCTIONS).await?, ADMINISTRATOR, "who owns the functions of the library");
    Ok(())
}

// --- [READING]

#[tokio::test]
async fn an_app_leaves_the_database_it_read_and_stays_whole_while_it_owns_a_table_there() -> Result<(), Box<dyn Error>> {
    let host = App::open().await?;
    let guest = host.beside("tests");
    let RoleNames { writer, reader, .. } = &guest.roles;
    guest.reconcile(guest.reading(&host)).await?;
    let objects = format!(
        "CREATE TABLE note (); ALTER TABLE note OWNER TO {writer}; ALTER DEFAULT PRIVILEGES FOR ROLE {writer} GRANT SELECT ON TABLES TO {reader};
         CREATE EXTENSION postgres_fdw; CREATE SERVER other FOREIGN DATA WRAPPER postgres_fdw; CREATE USER MAPPING FOR {writer} SERVER other"
    );
    host.execute(objects).await?;
    let before = guest.remaining().await?;
    assert_matches!(guest.drop_databases().await, Err(PostgresError::Refused { subject, .. }) if subject == format!("database `{}`", guest.name), "a table of another database belongs to the app");
    assert_eq!(guest.remaining().await?, before, "after the refusal");
    host.execute(format!("ALTER TABLE note OWNER TO {}", host.roles.writer)).await?;
    assert_eq!(guest.drop_databases().await?, [""; 0], "once it owns nothing there");
    Ok(())
}

#[tokio::test]
async fn an_app_given_its_own_database_leaves_the_one_it_read() -> Result<(), Box<dyn Error>> {
    let host = App::open().await?;
    let guest = host.beside("tests");
    let (writer, own) = (&guest.roles.writer, format!("{}_by_hand", guest.name));
    guest.reconcile(guest.reading(&host)).await?;
    guest.server.administer(format!("CREATE DATABASE {own} OWNER {writer}")).await?;
    guest.server.administer(format!("REVOKE ALL ON DATABASE {own} FROM PUBLIC")).await?;
    guest.reconcile(guest.spec()).await?;
    let keeps_own = permitted(login(guest.server.port, writer, guest.server.password, &own).await)?;
    assert_eq!(
        [host.admits(writer).await?, keeps_own, guest.admits(writer).await?],
        [false, true, true],
        "the database it read before, one it owns that no declaration names, and the one it was given"
    );
    assert_eq!(guest.left(guest.spec()).await?, None, "the next plan");
    Ok(())
}
