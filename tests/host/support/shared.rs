use core::error::Error;
use core::num::NonZero;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::nonpoison::Mutex;

use bollard::models::{ContainerCreateBody, EndpointSettings, ExecConfig, HostConfig, NetworkingConfig, PortBinding};
use nonempty_collections::NonEmptyArrayExt;
use secrecy::SecretString;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use tokio::net::UnixStream;
use zirbana::app::process::Ready;
use zirbana_deployment::host::Engine;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::ownership::{NAMESPACE, session};
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::ports::published;
use zirbana_docker::{ContainerSpec, Docker, Project};
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::{Client, LeaseKey};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::docker::Container;
use zirbana_postgres::installation::PORT;
use zirbana_postgres::{Endpoints, Server};
use zirbana_registry::PinnedImage;
use zirbana_valkey::container::{self, ServerConfig, Storage};

use super::endpoint::local_docker;
use super::{ENGINE, leases, unique};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PASSWORD: &str = "zirbana-trial";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Shared {
    pub(crate) port: NonZero<u16>,
    docker: Docker,
    project: Project,
}

impl Shared {
    pub(crate) async fn start(name: &str, image: PinnedImage, port: NonZero<u16>, body: ContainerCreateBody, check: Check, uploads: Vec<Upload>) -> Result<Self, Box<dyn Error>> {
        static HELD: Mutex<Vec<Client<UnixStream>>> = Mutex::new(Vec::new());
        let (docker, engine, key) = (local_docker().await?, Engine::read(ENGINE.into())?, LeaseKey::try_new(name)?);
        let folder = PathBuf::from(format!("/tmp/zirbana-host-{}", rustix::process::getuid().as_raw()));
        let (home, version) = (EngineHome::User(&folder), engine.version.as_str());
        let endpoint =
            Endpoint { socket: home.path(Location::Socket { version }), socket_lock: home.path(Location::SocketLock { version }), session_lock: home.path(Location::SessionLock { version }) };
        let held = endpoint.hold_or_start(&key, Ready::within().into(), async |report| leases(&folder)?.stdout(report).stderr(Stdio::null()).spawn()).await?;
        HELD.lock().push(held);

        let project = Project::new(NAMESPACE, format!("host-{name}-{}", version.replace('+', "-"))).owned_by(session(home, version, name)?);
        let binding = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some(String::new()) };
        let host_config = Some(HostConfig { port_bindings: Some([(format!("{port}/tcp"), Some(vec![binding]))].into()), ..HostConfig::default() });
        let networking_config = Some(NetworkingConfig { endpoints_config: Some([(project.network().name, EndpointSettings::default())].into()) });
        let body = ContainerCreateBody { host_config, networking_config, ..body };
        let spec = ContainerSpec { identity: name.to_owned(), name: project.container_name(name), project: project.clone(), image, body, probe: Probe { check: Some(check), .. }, uploads, .. };
        let starting = fs_err::File::create(folder.join(format!("{name}.lock")))?;
        starting.lock()?;
        let id = Box::pin(docker.converge(&spec)).await.map_err(|failures| format!("{failures:?}"))?;
        drop(starting);
        let bound = published(docker.container(&id).await?.as_slice()).into_iter().next();
        Ok(Self { port: bound.ok_or_else(|| io::Error::other(format!("Docker published no port of {}", spec.name)))?, docker, project })
    }

    pub(crate) fn login(&self, database: &str) -> PgConnectOptions {
        PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(self.port.get()).username("postgres").password(PASSWORD).database(database).ssl_mode(PgSslMode::Disable)
    }

    pub(crate) const fn server<'held>(&'held self, owner: &'held str, password: &'held SecretString) -> Server<'held> {
        let container = Container { docker: &self.docker, project: &self.project, name: "postgres" };
        let endpoints = Endpoints { server: self.port, password, container: Some(container), .. };
        Server { endpoints, owner, reserved_schemas: &["observed"], concurrency: const { NonZero::new(4).unwrap() }, .. }
    }

    pub(crate) async fn administered(&self, statement: impl Into<String>) -> Result<(), sqlx::Error> {
        let mut administrator = PgConnection::connect_with(&self.login("postgres")).await?;
        sqlx::raw_sql(AssertSqlSafe(statement.into())).execute(&mut administrator).await?;
        administrator.close().await
    }

    pub(crate) async fn created(&self, purpose: &str) -> Result<String, sqlx::Error> {
        let name = unique(purpose).replace('-', "_");
        self.administered(format!("CREATE DATABASE {name}")).await?;
        Ok(name)
    }

    pub(crate) fn connected(&self, database: &str) -> PgPool { PgPoolOptions::new().max_connections(8).connect_lazy_with(self.login(database)) }

    pub(crate) async fn pool(&self, purpose: &str) -> Result<PgPool, sqlx::Error> { self.created(purpose).await.map(|name| self.connected(&name)) }

    pub(crate) async fn output(&self, database: &str, command: &[&str]) -> Result<String, Box<dyn Error>> {
        let environment = [("PGUSER", "postgres"), ("PGPASSWORD", PASSWORD), ("PGDATABASE", database)].map(|(name, value)| format!("{name}={value}"));
        let program = ExecConfig { cmd: Some(command.iter().map(|&word| word.to_owned()).collect()), env: Some(environment.into()), ..ExecConfig::default() };
        Ok(String::from_utf8(self.docker.output(&self.project.container_name("postgres"), program).await?)?)
    }

    pub(crate) async fn dump(&self, database: &str, schema: &str) -> Result<String, Box<dyn Error>> {
        self.output(database, &["pg_dump", "--schema-only", "--restrict-key=tests", "--schema", schema]).await
    }

    pub(crate) async fn log(&self) -> Result<String, Box<dyn Error>> { Ok(self.docker.tail_logs(&self.project.container_name("postgres"), 100_000, Limits { bytes: 1 << 26, .. }).await?) }

    pub(crate) async fn dropped(&self, pool: &PgPool) -> Result<(), sqlx::Error> {
        self.administered(format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", pool.connect_options().get_database().unwrap_or_default())).await
    }

    pub(crate) async fn with_database<T, E: From<sqlx::Error>>(&self, purpose: &str, run: impl AsyncFnOnce(&str) -> Result<T, E>) -> Result<T, E> {
        let name = self.created(purpose).await?;
        let outcome = run(&name).await;
        self.administered(format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await?;
        outcome
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn postgres() -> Result<Shared, Box<dyn Error>> {
    let image = ServiceEngine::Postgres.image();
    let body = ContainerCreateBody {
        cmd: Some(["postgres", "-c", "listen_addresses=*", "-c", "max_connections=1000", "-c", "fsync=off"].map(str::to_owned).into()),
        env: Some(vec![format!("POSTGRES_PASSWORD={PASSWORD}")]),
        ..ContainerCreateBody::default()
    };
    let ready = ["pg_isready", "--host=127.0.0.1", "--username=postgres"].map(str::to_owned).into_nonempty_vec();
    Shared::start("postgres", PinnedImage::new(&image.reference, image.digest.clone(), None), PORT, body, Check::Command(ready), Vec::new()).await
}

pub(crate) fn cache_image(engine: container::Engine) -> PinnedImage {
    let image = match engine {
        container::Engine::Valkey => ServiceEngine::Valkey,
        container::Engine::Redis => ServiceEngine::Redis,
    }
    .image();
    PinnedImage::new(&image.reference, image.digest.clone(), None)
}

pub(crate) async fn cache(engine: container::Engine) -> Result<Shared, Box<dyn Error>> {
    let config = ServerConfig { engine, storage: Storage::Cache, max_memory: None, administrator: &SecretString::from(PASSWORD) };
    let environment = vec![format!("{}={PASSWORD}", container::Engine::PASSWORD_VARIABLE)];
    let body = ContainerCreateBody { cmd: Some(config.command().into()), env: Some(environment), ..ContainerCreateBody::default() };
    Shared::start(&engine.to_string(), cache_image(engine), zirbana_valkey::PORT, body, Check::Command(engine.ready()), vec![config.users()]).await
}
