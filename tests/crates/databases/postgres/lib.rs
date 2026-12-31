#![feature(array_try_map, default_field_values, nonpoison_mutex, sync_nonpoison)]

use core::error::Error;
use core::fmt::Debug;
use core::mem;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, LazyLock, nonpoison::Mutex};
use std::thread::{self, JoinHandle};

use bollard::models::ExecConfig;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{AssertSqlSafe, ConnectOptions, Connection, Decode, PgConnection, PgPool, Postgres, Type};
use tokio::runtime::Builder;
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana_docker::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, DockerError, Host, Label, Namespace, Project, ProjectClient};
use zirbana_docker_tests::{Object, docker, own, prepare, run_id, unique_name};
use zirbana_postgres::docker::{Configuration, Container, Evaluation, Instance, PoolerConfiguration, ServerTls};
use zirbana_postgres::installation::{ADMINISTRATOR, PORT};
use zirbana_postgres::pgbouncer::{Pooler, PoolerLimits, Routes};
use zirbana_postgres::schema::catalog::{Catalog, Scope};
use zirbana_postgres::schema::changes::Step;
use zirbana_postgres::schema::execution::{Limits, Session};
use zirbana_postgres::{Hosting, PostgresError, Server};
use zirbana_registry::PinnedImage;

// --- [VALUES] --------------------------------------------------------------------------

pub const PASSWORD: &str = "zirbana-trial";

static SECRET: LazyLock<SecretString> = LazyLock::new(|| PASSWORD.into());

static HELD: LazyLock<Arc<()>> = LazyLock::new(Arc::default);

static REMOVALS: Mutex<Vec<JoinHandle<Result<(), sqlx::Error>>>> = Mutex::new(Vec::new());

const NAMESPACE: Namespace = Namespace::new("zirbana-tests");

const NAME: &str = "postgres";

const CUTS: &str = "
CREATE SCHEMA observed;
CREATE TABLE observed.cut (at text);
CREATE TABLE observed.standing AS SELECT oid, nspname FROM pg_namespace;
CREATE FUNCTION observed.spring() RETURNS event_trigger LANGUAGE plpgsql SECURITY DEFINER AS $$
DECLARE reached text;
BEGIN
    IF EXISTS (SELECT FROM observed.standing former JOIN pg_namespace held USING (oid) WHERE held.nspname <> former.nspname) THEN RETURN; END IF;
    PERFORM set_config('observed.met', (coalesce(nullif(current_setting('observed.met', true), ''), '0')::int + 1)::text, true);
    reached := concat_ws(' ', tg_event, current_setting('observed.met'), current_query());
    IF reached NOT IN (SELECT at FROM observed.cut) THEN RAISE EXCEPTION '%', reached; END IF;
END $$;
REVOKE EXECUTE ON FUNCTION observed.spring() FROM PUBLIC;
CREATE EVENT TRIGGER cut_before ON ddl_command_start EXECUTE FUNCTION observed.spring();
CREATE EVENT TRIGGER cut_after ON ddl_command_end EXECUTE FUNCTION observed.spring();
";

const REPLICATION: &str = r#"
exec 2>&1
install --directory --owner=postgres --group=postgres --mode=0700 /var/lib/postgresql "$PGDATA" /run/postgresql
exec gosu postgres sh -ec '
serve() {
    pg_ctl --silent --pgdata="$1" --log="/tmp/$2.log" \
        --options="-c port=$3 -c primary_slot_name=$2 -c listen_addresses=0.0.0.0 -c archive_mode=on -c archive_command=\"test ! -e /tmp/unreachable\"" start
}
initdb --username=postgres --auth=trust --no-sync >/dev/null
echo "host all all all trust" >>"$PGDATA/pg_hba.conf"
serve "$PGDATA" main 5432
pg_basebackup --dbname="application_name=standby" --pgdata=/var/lib/postgresql/standby --write-recovery-conf --create-slot --slot=standby --checkpoint=fast --no-sync
serve /var/lib/postgresql/standby standby 5433
touch /tmp/ready
exec sleep infinity'
"#;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SHARED_SERVER]

#[derive(Debug, Clone)]
pub struct SharedServer {
    name: &'static str,
    pub port: NonZero<u16>,
    pub password: &'static SecretString,
    docker: ProjectClient,
    image: PinnedImage,
}

impl SharedServer {
    pub fn of_this_run() -> Result<Self, Box<dyn Error>> { Self::prepared(NAME) }

    pub fn of_the_oldest_version() -> Result<Self, Box<dyn Error>> { Self::prepared("postgres_18") }

    fn prepared(name: &'static str) -> Result<Self, Box<dyn Error>> {
        let (project, image) = (Project::new(NAMESPACE, run_id()?), image(name)?);
        let address = prepare(name, include_str!("server.sh"), [PASSWORD, &image.to_string(), name])?.parse::<SocketAddr>()?;
        Ok(Self { name, port: address.port().try_into()?, password: &SECRET, docker: engine(&project)?, image })
    }

    pub fn container(&self) -> String { self.docker.project.container_name(self.name) }

    pub fn login(&self, database: &str) -> PgConnectOptions { options(self.port, ADMINISTRATOR, self.password, database) }

    pub const fn server<'server>(&'server self, owner: &'server str) -> Instance<'server> {
        let administrator = zirbana_postgres::Connection { port: self.port, password: self.password, .. };
        let server = Server { administrator, hosting: Hosting::SelfHosted, owner, reserved_schemas: &["observed"], concurrency: const { NonZero::new(4).unwrap() }, .. };
        Container { docker: &self.docker, name: self.name, .. }.server(server)
    }

    pub const fn evaluation(&self) -> Evaluation<'_> { Evaluation { docker: &self.docker, image: &self.image } }

    pub async fn administer(&self, statement: impl Into<String>) -> Result<(), sqlx::Error> {
        let mut administrator = PgConnection::connect_with(&self.login(ADMINISTRATOR)).await?;
        sqlx::raw_sql(AssertSqlSafe(statement.into())).execute(&mut administrator).await?;
        administrator.close().await
    }

    // --- [DATABASES]

    pub fn reserve(&self, purpose: &str) -> Database {
        let name = unique(purpose).replace('-', "_");
        let pool = self.connect(&name);
        Database { name, pool, server: self.clone(), held: Arc::clone(&HELD) }
    }

    pub async fn database(&self, purpose: &str) -> Result<Database, sqlx::Error> {
        let database = self.reserve(purpose);
        self.administer(format!("CREATE DATABASE {}", database.name)).await.map(|()| database)
    }

    pub fn connect(&self, database: &str) -> PgPool { PgPoolOptions::new().max_connections(8).connect_lazy_with(self.login(database)) }

    // --- [PROGRAMS]

    pub async fn output(&self, database: &str, command: &[&str]) -> Result<String, Box<dyn Error>> {
        let environment = [("PGUSER", ADMINISTRATOR), ("PGPASSWORD", PASSWORD), ("PGDATABASE", database)].map(|(name, value)| format!("{name}={value}"));
        let environment = ExecConfig { env: Some(environment.into()), ..ExecConfig::default() };
        Ok(String::from_utf8(self.docker.commands(&self.container()).with(environment).exec(command).await?)?)
    }
}

// --- [DATABASE]

#[derive(Debug)]
pub struct Database {
    pub name: String,
    pub pool: PgPool,
    pub server: SharedServer,
    held: Arc<()>,
}

impl Database {
    pub async fn login(&self, role: &str) -> Result<PgConnection, sqlx::Error> { login(self.server.port, role, self.server.password, &self.name).await }

    pub async fn execute(&self, statements: impl Into<String>) -> Result<(), sqlx::Error> { sqlx::raw_sql(AssertSqlSafe(statements.into())).execute(&self.pool).await.map(drop) }

    pub async fn value<T>(&self, query: impl Into<String>) -> Result<T, sqlx::Error>
    where T: for<'row> Decode<'row, Postgres> + Type<Postgres> + Send + Unpin {
        sqlx::query_scalar(AssertSqlSafe(query.into())).fetch_one(&self.pool).await
    }

    // --- [SCHEMA]

    pub async fn catalog(&self) -> Result<Catalog, sqlx::Error> { Catalog::read(&mut *self.pool.acquire().await?, &Scope { .. }).await }

    pub async fn describe(&self, statements: impl Into<String>) -> Result<Catalog, sqlx::Error> {
        let mut transaction = self.pool.begin().await?;
        sqlx::raw_sql(AssertSqlSafe(statements.into())).execute(&mut *transaction).await?;
        let catalog = Catalog::read(&mut transaction, &Scope { .. }).await?;
        transaction.rollback().await.map(|()| catalog)
    }

    pub async fn definition(&self, schemas: &str) -> Result<BTreeSet<String>, Box<dyn Error>> {
        let dump = self.server.output(&self.name, &["pg_dump", "--schema-only", "--restrict-key=tests", "--schema", schemas]).await?.replace(&self.name, "declared");
        let is_compared = |line: &&str| !["COMMENT ON SCHEMA", "CREATE STATISTICS"].iter().any(|former| line.starts_with(former));
        Ok(dump.lines().filter(is_compared).map(|line| line.trim_end_matches(',').to_owned()).collect())
    }

    pub async fn run(&self, steps: impl IntoIterator<Item = &Step>, limits: Limits) -> Result<(), PostgresError> {
        let options = self.server.login(&self.name);
        let (mut owner, mut companion) = (options.connect().await?, options.connect().await?);
        Session::open(&mut owner, &mut companion, limits, &|_| ()).await?.run(steps).await
    }

    pub async fn cut_at_each_statement<T>(&self, change: impl AsyncFn() -> Result<T, PostgresError>, stands: impl AsyncFn(&str) -> Result<(), Box<dyn Error>>) -> Result<T, Box<dyn Error>> {
        self.execute(CUTS).await?;
        let mut cuts = 0;
        loop {
            let failure = match change().await {
                Ok(changed) => {
                    assert_ne!(cuts, 0, "the change runs no DDL statement");
                    self.execute("DROP EVENT TRIGGER cut_before; DROP EVENT TRIGGER cut_after").await?;
                    return Ok(changed);
                }
                Err(failure) => failure,
            };
            let answer = failure.query().and_then(sqlx::Error::as_database_error).filter(|answer| answer.code().as_deref() == Some("P0001"));
            let Some(cut) = answer.map(|answer| answer.message().to_owned()) else { return Err(failure.into()) };
            sqlx::query("INSERT INTO observed.cut VALUES ($1)").bind(&cut).execute(&self.pool).await?;
            stands(&cut).await?;
            cuts += 1;
        }
    }

    // --- [REMOVAL]

    async fn remove(options: &PgConnectOptions, name: &str) -> Result<(), sqlx::Error> {
        const REMOVALS: &str = "SELECT format('DROP DATABASE IF EXISTS %I WITH (FORCE)', datname) FROM pg_database WHERE starts_with(datname::text, $1)";
        let mut administrator = options.connect().await?;
        for removal in sqlx::query_scalar::<_, String>(REMOVALS).bind(name).fetch_all(&mut administrator).await? {
            sqlx::raw_sql(AssertSqlSafe(removal)).execute(&mut administrator).await?;
        }
        administrator.close().await
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        let (options, name) = (self.server.login(ADMINISTRATOR), self.name.clone());
        let removing = move || Builder::new_current_thread().enable_all().build().map_err(sqlx::Error::Io)?.block_on(Self::remove(&options, &name));
        REMOVALS.lock().push(thread::spawn(removing));
        let begun = if Arc::strong_count(&self.held) == 2 { mem::take(&mut *REMOVALS.lock()) } else { Vec::new() };
        let ended = begun.into_iter().map(JoinHandle::join).collect::<Vec<_>>();
        assert!(ended.iter().all(|ended| matches!(ended, Ok(Ok(())))) || thread::panicking(), "databases of the case are still there: {ended:?}");
    }
}

// --- [OWN_SERVER]

#[derive(Debug)]
pub struct OwnServer {
    pub port: NonZero<u16>,
    pub password: SecretString,
    pub docker: ProjectClient,
    pub configuration: Configuration,
}

impl OwnServer {
    pub async fn start() -> Result<Self, Box<dyn Error>> { Self::with(NAME, BTreeMap::new()).await }

    pub async fn with(name: &str, settings: BTreeMap<String, String>) -> Result<Self, Box<dyn Error>> {
        Self::of(Configuration { image: image(name)?, settings, memory: const { NonZero::new(1 << 30) }, .. }).await
    }

    pub async fn of(configuration: Configuration) -> Result<Self, Box<dyn Error>> {
        let project = Project::new(NAMESPACE, unique("own"));
        own(None, &[Object::Labelled(&NAMESPACE.key(Label::Project), &project.name)])?;
        let [port] = unused_ports()?;
        let mut server = Self { port, password: "zirbana\"trial".into(), docker: engine(&project)?, configuration };
        loop {
            match Box::pin(server.server().run(&server.configuration)).await {
                Err(PostgresError::Docker(taken)) if taken.allocated_port().is_some() => [server.port] = unused_ports()?,
                started => break Ok(started.map(|_| server)?),
            }
        }
    }

    pub fn container(&self) -> String { self.docker.project.container_name(NAME) }

    pub const fn server(&self) -> Instance<'_> {
        let administrator = zirbana_postgres::Connection { port: self.port, password: &self.password, .. };
        let server = Server { administrator, hosting: Hosting::SelfHosted, owner: "tests", concurrency: const { NonZero::new(2).unwrap() }, .. };
        Container { docker: &self.docker, name: NAME, .. }.server(server)
    }

    pub fn beside<'own>(&'own self, name: &'own str) -> io::Result<Pooler<'own>> { unused_ports().map(|[port]| Container { docker: &self.docker, name, .. }.pooler(port, &self.password)) }

    pub async fn pool(&self, pooler: &Pooler<'_>, databases: &[&str], limits: PoolerLimits, client_tls: Option<ServerTls>) -> Result<(), Box<dyn Error>> {
        let logins = self.server().login_secrets(&limits.users.keys().map(String::as_str).collect::<Vec<_>>()).await?;
        let routes = Routes::fixed(databases.iter().copied(), &url::Host::Domain(NAME.to_owned()), PORT);
        let configuration = PoolerConfiguration { client_tls, logins, limits, routes, .. };
        pooler.run(&configuration, pooler.spec(self.configuration.image.clone())?, const { Duration::from_mins(1) }).await?;
        Ok(())
    }

    pub fn configured(&self, settings: &BTreeMap<String, String>) -> Configuration { Configuration { settings: settings.clone(), ..self.configuration.clone() } }

    pub async fn login(&self, port: NonZero<u16>, role: &str, database: &str) -> Result<PgConnection, sqlx::Error> { login(port, role, &self.password, database).await }

    pub async fn execute(&self, database: &str, statements: &[&str]) -> Result<(), sqlx::Error> {
        let mut session = self.login(self.port, ADMINISTRATOR, database).await?;
        for statement in statements {
            sqlx::raw_sql(AssertSqlSafe((*statement).to_owned())).execute(&mut session).await?;
        }
        session.close().await
    }

    pub async fn value<T>(&self, database: &str, query: &str) -> Result<T, sqlx::Error>
    where T: for<'row> Decode<'row, Postgres> + Type<Postgres> + Send + Unpin {
        let mut session = self.login(self.port, ADMINISTRATOR, database).await?;
        let value = sqlx::query_scalar(AssertSqlSafe(query.to_owned())).fetch_one(&mut session).await?;
        session.close().await.map(|()| value)
    }

    pub async fn until(&self, database: &str, condition: &str) -> Result<(), Box<dyn Error>> {
        eventually(async || Ok(self.value::<bool>(database, &format!("SELECT {condition}")).await?.ok_or(condition))).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn image(name: &str) -> Result<PinnedImage, Box<dyn Error>> { Ok(zirbana_docker_tests::image(name)?.parse()?) }

pub fn stated(settings: &[(&str, &str)]) -> BTreeMap<String, String> { settings.iter().map(|&(name, value)| (name.to_owned(), value.to_owned())).collect() }

fn engine(project: &Project) -> Result<ProjectClient, DockerError> { Ok(Docker::connect(Host::socket(Path::new(SYSTEM_SOCKET)))?.project(project, const { NonZero::new(4).unwrap() })) }

pub fn unique(purpose: &str) -> String { format!("{purpose}-{:012x}", Uuid::new_v4().as_u128() >> 80) }

pub fn unused_ports<const COUNT: usize>() -> io::Result<[NonZero<u16>; COUNT]> {
    let listeners = [(); COUNT].try_map(|()| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))?;
    listeners.each_ref().try_map(|listener| NonZero::try_from(listener.local_addr()?.port()).map_err(io::Error::other))
}

pub fn replicated_server() -> Result<[NonZero<u16>; 2], Box<dyn Error>> {
    let (name, image) = (unique_name("zirbana-postgres")?, zirbana_docker_tests::image("postgres")?);
    let run =
        ["run", "--detach", "--init", "--name", &name, "--publish=127.0.0.1::5432", "--publish=127.0.0.1::5433", "--tmpfs=/var/lib/postgresql:size=2g", "--entrypoint=sh", &image, "-ec", REPLICATION];
    docker(&run, "")?;
    let ready = docker(&["exec", &name, "timeout", "60", "sh", "-c", "until test -e /tmp/ready; do sleep 0.1; done"], "");
    ready.map_err(|failure| format!("{failure}{}", docker(&["logs", &name], "").unwrap_or_default()))?;
    let port = |inner: &str| Ok::<_, Box<dyn Error>>(NonZero::try_from(docker(&["port", &name, inner], "")?.parse::<SocketAddr>()?.port())?);
    Ok([port("5432/tcp")?, port("5433/tcp")?])
}

// --- [SESSIONS]

pub fn options(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> PgConnectOptions {
    PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(port.get()).username(role).password(password.expose_secret()).database(database).ssl_mode(PgSslMode::Disable)
}

pub async fn login(port: NonZero<u16>, role: &str, password: &SecretString, database: &str) -> Result<PgConnection, sqlx::Error> {
    PgConnection::connect_with(&options(port, role, password, database)).await
}

pub fn sqlstate<T>(outcome: Result<T, sqlx::Error>) -> Result<Option<String>, sqlx::Error> {
    match outcome {
        Ok(_) => Ok(None),
        Err(sqlx::Error::Database(answer)) => Ok(answer.code().map(std::borrow::Cow::into_owned)),
        Err(other) => Err(other),
    }
}

// --- [WAITS]

pub async fn eventually<T, Pending: Debug>(mut observe: impl AsyncFnMut() -> Result<Result<T, Pending>, Box<dyn Error>>) -> Result<T, Box<dyn Error>> {
    let mut last = None;
    let settling = async {
        loop {
            match observe().await? {
                Ok(settled) => break Ok(settled),
                Err(pending) => last = Some(pending),
            }
            sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(Duration::from_mins(2), settling).await.unwrap_or_else(|_elapsed| Err(format!("still pending: {last:?}").into()))
}

pub async fn until(pool: &PgPool, condition: impl AsRef<str>) -> Result<(), Box<dyn Error>> {
    let condition = condition.as_ref();
    eventually(async || Ok(sqlx::query_scalar::<_, bool>(AssertSqlSafe(format!("SELECT {condition}"))).fetch_one(pool).await?.ok_or(condition))).await
}

// --- [INTERRUPTION]

pub async fn both<One, Other, E>(one: impl Future<Output = Result<One, E>>, other: impl Future<Output = Result<Other, E>>) -> Result<(One, Other), E> {
    let (one, other) = tokio::join!(one, other);
    Ok((one?, other?))
}
