use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount};
use itertools::Itertools;
use rand::distr::{Alphanumeric, SampleString};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretString};
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::helpers::HelperContainer;
use zirbana_docker::projects::Namespace;
use zirbana_docker::{Docker, DockerError};
use zirbana_terminal::process::{CommandError, CommandOutput};

use super::containers::{self, READY, Storage};
use crate::connection::{MAINTENANCE_SETTINGS, literal};
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, PORT};
use crate::replica::Replica;
use crate::server::Server;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const WORKING_DIRECTORY: &str = "/tmp";

const ANSWERING: &str = "until pg_isready --quiet --host=127.0.0.1 --username=postgres || [ $? -gt 2 ]; do sleep 0.05; done";

const UNLIMITED: Limits = Limits { within: Duration::MAX, bytes: usize::MAX };

static PROGRAM_SETTINGS: LazyLock<Vec<(&str, &str)>> = LazyLock::new(|| [MAINTENANCE_SETTINGS, &[("event_triggers", "off")]].concat());

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) struct Helper<'run> {
    pub(super) docker: &'run Docker,
    pub(super) id: &'run str,
}

#[derive(Clone, Copy)]
pub(super) struct Session<'run> {
    pub(super) helper: Helper<'run>,
    pub(super) host: &'run str,
    pub(super) database: &'run str,
    pub(super) user: &'run str,
    pub(super) password: &'run SecretString,
    pub(super) settings: &'run [(&'run str, &'run str)],
}

pub(super) struct Disposable<'request> {
    pub(super) image: String,
    pub(super) network: String,
    pub(super) password: &'request SecretString,
    pub(super) settings: &'request BTreeMap<String, String>,
    pub(super) in_memory: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PROGRAMS]

impl<'run> Helper<'run> {
    pub(super) fn administrator<'session>(self, host: &'session str, database: &'session str, password: &'session SecretString) -> Session<'session>
    where 'run: 'session {
        Session { helper: self, host, database, user: ADMINISTRATOR, password, settings: &PROGRAM_SETTINGS }
    }
}

impl Session<'_> {
    pub(super) async fn run(self, program: &str, arguments: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, PostgresError> {
        let Self { helper: Helper { docker, id }, host, database, user, password, settings } = self;
        let environment = [
            format!("PGHOST={host}"),
            format!("PGPORT={PORT}"),
            format!("PGDATABASE={database}"),
            format!("PGUSER={user}"),
            format!("PGPASSWORD={}", password.expose_secret()),
            format!("PGOPTIONS=-c client_encoding=UTF8 {}", options(settings)),
        ];
        let command = iter::once(&program).chain(arguments).map(|&word| word.to_owned()).collect();
        let config = ExecConfig { cmd: Some(command), env: Some(environment.into()), ..ExecConfig::default() };
        Ok(docker.capture(id, config, input, UNLIMITED).await?.success(|| program.to_owned()).map_err(DockerError::exited(id))?)
    }

    pub(super) async fn psql(self, sql: &[u8], arguments: &[&str]) -> Result<Vec<u8>, PostgresError> {
        match (sql, arguments) {
            ([], []) => Ok(Vec::new()),
            _ => self.run("psql", &[&["-XqAt", "-v", "ON_ERROR_STOP=1"], arguments].concat(), (!sql.is_empty()).then_some(sql)).await,
        }
    }
}

pub(super) fn draw() -> SecretString { Alphanumeric.sample_string(&mut UnwrapErr(SysRng), 32).into() }

fn options(settings: &[(&str, &str)]) -> impl core::fmt::Display { settings.iter().map(|(name, value)| format!("-c {name}={value}")).join(" ") }

pub(super) async fn query(docker: &Docker, container: &str, database: &str, sql: &str) -> Result<Vec<u8>, PostgresError> {
    let command = ["psql", "-XqAt", "-U", ADMINISTRATOR, "-d", database, "-v", "ON_ERROR_STOP=1"].map(str::to_owned).into();
    let environment = vec![format!("PGOPTIONS={} -c session_preload_libraries=", options(&PROGRAM_SETTINGS))];
    let config = ExecConfig { cmd: Some(command), env: Some(environment), ..ExecConfig::default() };
    Ok(docker.capture(container, config, Some(sql.as_bytes()), Limits { .. }).await?.success(|| "psql".to_owned()).map_err(DockerError::exited(container))?)
}

// --- [CONTAINERS]

impl Server<'_> {
    pub(super) async fn with_client<T>(&self, run: impl AsyncFnOnce(Helper<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let container = self.container()?;
        let network = format!("container:{}", container.unit());
        let client = HelperContainer::start(container.docker, &container.project.namespace, body(container.image().await?, network, None), None).await?;
        let outcome = run(Helper { docker: container.docker, id: client.id() }).await;
        PostgresError::cleaned(outcome, client.close().await.map_err(PostgresError::from))
    }
}

impl Replica {
    pub(super) async fn create<'session>(&self, administrator: Session<'session>, target: &'session str, held: &BTreeSet<String>) -> Result<Session<'session>, PostgresError> {
        let created = format!("{}SELECT format({}, :'target') \\gexec\n", self.create_roles(held), literal(&self.create));
        administrator.psql(created.as_bytes(), &["-v", &format!("target={target}")]).await?;
        Ok(Session { database: target, ..administrator })
    }
}

pub(super) async fn with_disposable<T>(
    docker: &Docker,
    namespace: &Namespace,
    Disposable { image, network, password, settings, in_memory }: Disposable<'_>,
    run: impl AsyncFnOnce(Helper<'_>) -> Result<T, PostgresError>,
) -> Result<T, PostgresError> {
    let isolated = ["listen_addresses=127.0.0.1", "archive_mode=off", "ssl=off", "cron.launch_active_jobs=off"];
    let (server, uploads) = containers::server(password, settings, 1 << 30, Storage::Memory { settings: &isolated });
    let mounts = server.host_config.and_then(|host| host.mounts).filter(|_| in_memory);
    let container = HelperContainer::start(docker, namespace, ContainerCreateBody { env: server.env, ..body(image, network, mounts) }, None).await?;
    let id = container.id();
    let serving = async {
        let command = iter::once("docker-entrypoint.sh".to_owned()).chain(server.cmd.into_iter().flatten()).collect();
        let CommandOutput { status, stderr, .. } = container.run(command, Limits { within: Duration::MAX, .. }).await?;
        Err(DockerError::exited(id)(CommandError { command: "postgres".to_owned(), status, diagnostic: String::from_utf8_lossy_owned(stderr) }))
    };
    let outcome = async {
        docker.upload(id, &uploads).await?;
        tokio::select! {
            biased;
            ended = serving => ended.map_err(PostgresError::from),
            outcome = async {
                let waiting = ["sh", "-c", ANSWERING].map(str::to_owned).into();
                container.run(waiting, Limits { within: READY, .. }).await?.success(|| "pg_isready".to_owned()).map_err(DockerError::exited(id))?;
                run(Helper { docker, id }).await
            } => outcome,
        }
    };
    PostgresError::cleaned(Box::pin(outcome).await, container.close().await.map_err(PostgresError::from))
}

fn body(image: String, network: String, mounts: Option<Vec<Mount>>) -> ContainerCreateBody {
    ContainerCreateBody {
        image: Some(image),
        working_dir: Some(WORKING_DIRECTORY.to_owned()),
        host_config: Some(HostConfig { network_mode: Some(network), mounts, shm_size: Some(1 << 30), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    }
}
