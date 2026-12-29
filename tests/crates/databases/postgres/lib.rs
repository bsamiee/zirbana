#![feature(default_field_values, deref_patterns)]

use core::error::Error;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::net::TcpListener;
use std::path::Path;
use std::{env, io};

use bollard::models::ExecConfig;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, DockerError, Host, Label, Namespace, Project};
use zirbana_docker_tests::{Object, docker, own, unique_name};
use zirbana_postgres::docker::{Configuration, Container};
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::{Hosting, PostgresError, Server};
use zirbana_registry::PinnedImage;

// --- [VALUES] --------------------------------------------------------------------------

pub const PASSWORD: &str = "zirbana-trial";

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

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SHARED_SERVER]

#[derive(Debug, Clone)]
pub struct SharedServer {
    pub port: NonZero<u16>,
    docker: Docker,
    project: Project,
}

impl SharedServer {
    pub fn of_this_run() -> Result<Self, Box<dyn Error>> {
        let stated = |name: &str| env::var(name).map_err(|_| format!("{name} is not set. Run this case through `cargo nextest run --profile host`, which starts the server"));
        Ok(Self { port: stated("ZIRBANA_TESTS_POSTGRES")?.parse()?, docker: engine()?, project: Project::new(NAMESPACE, stated("NEXTEST_RUN_ID")?) })
    }

    #[must_use]
    pub fn login(&self, database: &str) -> PgConnectOptions { options(self.port, ADMINISTRATOR, &PASSWORD.into(), database) }

    #[must_use]
    pub const fn server<'server>(&'server self, owner: &'server str, password: &'server SecretString) -> Server<'server> {
        let administrator = zirbana_postgres::Connection { port: self.port, password, .. };
        let hosting = Hosting::SelfHosted { pooler: None, former_administrator: None, container: Some(Container { docker: &self.docker, project: &self.project, name: NAME }) };
        Server { administrator, hosting, owner, reserved_schemas: &["observed"], concurrency: const { NonZero::new(4).unwrap() }, .. }
    }

    pub async fn administer(&self, statement: impl Into<String>) -> Result<(), sqlx::Error> {
        let mut administrator = PgConnection::connect_with(&self.login(ADMINISTRATOR)).await?;
        sqlx::raw_sql(AssertSqlSafe(statement.into())).execute(&mut administrator).await?;
        administrator.close().await
    }

    // --- [DATABASES]

    pub async fn create_database(&self, purpose: &str) -> Result<String, sqlx::Error> {
        let name = unique(purpose).replace('-', "_");
        self.administer(format!("CREATE DATABASE {name}")).await?;
        Ok(name)
    }

    #[must_use]
    pub fn connect(&self, database: &str) -> PgPool { PgPoolOptions::new().max_connections(8).connect_lazy_with(self.login(database)) }

    pub async fn pool(&self, purpose: &str) -> Result<PgPool, sqlx::Error> { self.create_database(purpose).await.map(|name| self.connect(&name)) }

    pub async fn drop_database(&self, pool: &PgPool) -> Result<(), sqlx::Error> {
        self.administer(format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", pool.connect_options().get_database().unwrap_or_default())).await
    }

    pub async fn with_database<T, E: From<sqlx::Error>>(&self, purpose: &str, run: impl AsyncFnOnce(&str) -> Result<T, E>) -> Result<T, E> {
        let name = self.create_database(purpose).await?;
        let outcome = run(&name).await;
        let dropped = self.drop_database(&self.connect(&name)).await;
        let value = outcome?;
        dropped?;
        Ok(value)
    }

    // --- [PROGRAMS]

    pub async fn output(&self, database: &str, command: &[&str]) -> Result<String, Box<dyn Error>> {
        let environment = [("PGUSER", ADMINISTRATOR), ("PGPASSWORD", PASSWORD), ("PGDATABASE", database)].map(|(name, value)| format!("{name}={value}"));
        let program = ExecConfig { cmd: Some(command.iter().map(|&word| word.to_owned()).collect()), env: Some(environment.into()), ..ExecConfig::default() };
        Ok(String::from_utf8(self.docker.output(&self.project.container_name(NAME), program).await?)?)
    }

    pub async fn definition(&self, database: &str, schemas: &str) -> Result<BTreeSet<String>, Box<dyn Error>> {
        let dump = self.output(database, &["pg_dump", "--schema-only", "--restrict-key=tests", "--schema", schemas]).await?.replace(database, "declared");
        Ok(dump.lines().filter(|line| !line.starts_with("COMMENT ON SCHEMA")).map(|line| line.trim_end_matches(',').to_owned()).collect())
    }
}

// --- [OWN_SERVER]

#[derive(Debug)]
pub struct OwnServer {
    pub ports: [NonZero<u16>; 2],
    pub password: SecretString,
    pub docker: Docker,
    pub project: Project,
    configuration: Configuration,
}

impl OwnServer {
    pub async fn start(image: PinnedImage, settings: &BTreeMap<String, String>) -> Result<Self, Box<dyn Error>> {
        Self::of(Configuration { image, settings: settings.clone(), memory: const { NonZero::new(1 << 30) }, .. }).await
    }

    pub async fn of(configuration: Configuration) -> Result<Self, Box<dyn Error>> {
        let (docker, project) = (engine()?, Project::new(NAMESPACE, unique("own")));
        own(None, &[Object::Labelled(&NAMESPACE.key(Label::Project), &project.name)])?;
        let mut server = Self { ports: unused_ports()?, password: "zirbana\"trial".into(), docker, project, configuration };
        loop {
            match Box::pin(server.server().run(&server.configuration)).await {
                Err(PostgresError::Docker(deref!(DockerError::PortAllocated { .. }))) => server.ports = unused_ports()?,
                started => break Ok(started.map(|()| server)?),
            }
        }
    }

    #[must_use]
    pub fn container(&self) -> String { self.project.container_name(NAME) }

    #[must_use]
    pub const fn server(&self) -> Server<'_> {
        let [port, pooler] = self.ports;
        let administrator = zirbana_postgres::Connection { port, password: &self.password, .. };
        let hosting = Hosting::SelfHosted { pooler: Some(pooler), former_administrator: None, container: Some(Container { docker: &self.docker, project: &self.project, name: NAME }) };
        Server { administrator, hosting, owner: "tests", concurrency: const { NonZero::new(2).unwrap() }, .. }
    }

    #[must_use]
    pub fn configuration(&self, settings: &BTreeMap<String, String>) -> Configuration { Configuration { settings: settings.clone(), ..self.configuration.clone() } }

    pub async fn login(&self, port: NonZero<u16>, role: &str, database: &str) -> Result<PgConnection, sqlx::Error> { login(port, role, &self.password, database).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn image(name: &str) -> Result<PinnedImage, Box<dyn Error>> { Ok(zirbana_docker_tests::image(name)?.parse()?) }

fn engine() -> Result<Docker, DockerError> { Docker::connect(Host::socket(Path::new(SYSTEM_SOCKET))) }

#[must_use]
pub fn unique(purpose: &str) -> String { format!("{purpose}-{:012x}", Uuid::new_v4().as_u128() >> 80) }

fn unused_ports() -> io::Result<[NonZero<u16>; 2]> {
    let (one, two) = (TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?, TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?);
    let port = |listener: &TcpListener| NonZero::new(listener.local_addr()?.port()).ok_or_else(|| io::Error::other("the system gave port 0"));
    Ok([port(&one)?, port(&two)?])
}

pub fn oldest_server() -> Result<NonZero<u16>, Box<dyn Error>> {
    let (name, password) = (unique_name("zirbana-postgres")?, format!("--env=POSTGRES_PASSWORD={PASSWORD}"));
    docker(&["run", "--detach", "--name", &name, "--publish=127.0.0.1::5432", "--tmpfs=/var/lib/postgresql", &password, &zirbana_docker_tests::image("postgres_18")?], "")?;
    docker(&["exec", &name, "sh", "-c", "until pg_isready --quiet --host=127.0.0.1; do sleep 0.1; done"], "")?;
    Ok(NonZero::try_from(docker(&["port", &name, "5432/tcp"], "")?.parse::<SocketAddr>()?.port())?)
}

// --- [SESSIONS]

#[must_use]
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

pub async fn until(pool: &PgPool, condition: impl AsRef<str>) -> Result<(), Box<dyn Error>> {
    let holding = async {
        while !sqlx::query_scalar::<_, bool>(AssertSqlSafe(format!("SELECT {}", condition.as_ref()))).fetch_one(pool).await? {
            sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, sqlx::Error>(())
    };
    Ok(timeout(Duration::from_secs(60), holding).await.map_err(|_elapsed| format!("still false: {}", condition.as_ref()))??)
}

// --- [INTERRUPTION]

pub async fn cut_at_each_statement<T>(pool: &PgPool, change: impl AsyncFn() -> Result<T, PostgresError>, stands: &impl AsyncFn(&str) -> Result<(), Box<dyn Error>>) -> Result<T, Box<dyn Error>> {
    sqlx::raw_sql(CUTS).execute(pool).await?;
    let mut cuts = 0;
    loop {
        let failure = match change().await {
            Ok(changed) => {
                assert_ne!(cuts, 0, "the change runs no DDL statement");
                sqlx::raw_sql("DROP EVENT TRIGGER cut_before; DROP EVENT TRIGGER cut_after").execute(pool).await?;
                return Ok(changed);
            }
            Err(failure) => failure,
        };
        let answer = failure.query().and_then(sqlx::Error::as_database_error).filter(|answer| answer.code().as_deref() == Some("P0001"));
        let Some(cut) = answer.map(|answer| answer.message().to_owned()) else { return Err(failure.into()) };
        sqlx::query("INSERT INTO observed.cut VALUES ($1)").bind(&cut).execute(pool).await?;
        stands(&cut).await?;
        cuts += 1;
    }
}
