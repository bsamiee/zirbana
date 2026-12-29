use core::{iter, time::Duration};
use std::collections::BTreeMap;

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig};
use itertools::Itertools;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde_json::Deserializer;
use zirbana_docker::{Docker, DockerError, containers::exec::Limits, containers::temporary, projects::Namespace};
use zirbana_terminal::process::{CommandError, CommandOutput};

use super::containers::{READY, Storage, server};
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, PORT};
use crate::server::{MAINTENANCE_SETTINGS, Server};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const WORKING_DIRECTORY: &str = "/tmp";

const START: &str = r#"install --directory --owner=postgres --group=postgres --mode=0700 "$PGDATA" /run/postgresql
exec gosu postgres sh -ec 'initdb --username=postgres --auth=trust --no-sync >/dev/null; exec "$@"' sh "$@""#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(super) struct Session<'run> {
    pub(super) docker: &'run Docker,
    pub(super) container: &'run str,
    pub(super) password: Option<&'run SecretString> = None,
    pub(super) database: &'run str = ADMINISTRATOR,
    pub(super) user: &'run str = ADMINISTRATOR,
    pub(super) settings: &'run [&'run [(&'run str, &'run str)]] = &[MAINTENANCE_SETTINGS, &[("event_triggers", "off"), ("session_preload_libraries", ""), ("role", ADMINISTRATOR)]],
    pub(super) limits: Limits = Limits { .. },
}

impl Session<'_> {
    pub(super) async fn run(self, program: &str, arguments: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, PostgresError> {
        let Self { docker, container, password, database, user, settings, limits } = self;
        let options = iter::once(&("client_encoding", "UTF8")).chain(settings.iter().copied().flatten()).map(|(name, value)| format!("-c {name}={value}")).join(" ");
        let environment = [format!("PGPORT={PORT}"), format!("PGDATABASE={database}"), format!("PGUSER={user}"), format!("PGOPTIONS={options}")];
        let through = password.map(|password| ["PGHOST=127.0.0.1".to_owned(), format!("PGPASSWORD={}", password.expose_secret())]);
        let command = iter::once(&program).chain(arguments).map(|&word| word.to_owned()).collect();
        let config = ExecConfig { cmd: Some(command), env: Some(environment.into_iter().chain(through.into_iter().flatten()).collect()), ..ExecConfig::default() };
        Ok(docker.capture(container, config, input, limits).await?.success(|| program.to_owned()).map_err(DockerError::exited(container))?)
    }

    pub(super) async fn psql(self, sql: &[u8], arguments: &[&str]) -> Result<Vec<u8>, PostgresError> {
        match (sql, arguments) {
            ([], []) => Ok(Vec::new()),
            _ => self.run("psql", &[&["-XqAt", "-v", "ON_ERROR_STOP=1"], arguments].concat(), Some(sql)).await,
        }
    }

    pub(super) async fn read<T: DeserializeOwned>(self, sql: &[u8]) -> Result<T, PostgresError> { PostgresError::decode("psql", Deserializer::from_slice(&self.psql(sql, &[]).await?)) }

    pub(super) async fn read_lines<T: DeserializeOwned>(self, sql: &[u8], arguments: &[&str]) -> Result<Vec<T>, PostgresError> {
        let printed = self.psql(sql, arguments).await?;
        printed.split(|&byte| byte == b'\n').filter(|line| !line.is_empty()).map(|line| PostgresError::decode("psql", Deserializer::from_slice(line))).collect()
    }
}

pub(super) struct TemporaryServer<'request> {
    pub(super) image: &'request str,
    pub(super) settings: &'request BTreeMap<String, String>,
    pub(super) storage: Storage,
}

impl TemporaryServer<'_> {
    pub(super) async fn with_server<T>(self, docker: &Docker, namespace: &Namespace, run: impl AsyncFnOnce(Session<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        const ISOLATED: [(&str, &str); 7] =
            [("listen_addresses", "127.0.0.1"), ("archive_mode", "off"), ("autovacuum", "off"), ("ssl", "off"), ("cron.launch_active_jobs", "off"), ("shared_buffers", "128MB"), ("huge_pages", "off")];
        let (serving, uploads) = server(self.settings, &[self.storage.settings(), &ISOLATED].concat());
        let host = HostConfig { network_mode: Some("none".to_owned()), mounts: self.storage.mount(None), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(self.image.to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
        let command = ["sh", "-ec", START, "sh"].map(str::to_owned).into_iter().chain(serving).collect();
        let running = async |session: Session<'_>| {
            let id = session.container;
            docker.upload(id, &uploads).await?;
            let serving = async {
                let config = ExecConfig { cmd: Some(command), ..ExecConfig::default() };
                let CommandOutput { status, stderr, .. } = docker.capture(id, config, None, Limits { within: Duration::MAX, .. }).await?;
                Err(DockerError::exited(id)(CommandError { command: "postgres".to_owned(), status, diagnostic: String::from_utf8_lossy_owned(stderr) }))
            };
            tokio::select! {
                biased;
                ended = serving => ended.map_err(PostgresError::from),
                outcome = async {
                    let waiting = Session { limits: Limits { within: READY, .. }, ..session };
                    waiting.run("sh", &["-c", "until pg_isready --quiet; do [ $? -le 2 ] || exit; sleep 0.02; done"], None).await?;
                    run(session).await
                } => outcome,
            }
        };
        with_container(docker, namespace, body, (ADMINISTRATOR, None), running).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Server<'_> {
    pub(super) async fn with_client<T>(&self, run: impl AsyncFnOnce(Session<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let container = self.container()?;
        let host = HostConfig { network_mode: Some(format!("container:{}", container.primary_name())), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(container.docker.image_of(&container.primary_name()).await?.id.to_string()), host_config: Some(host), ..ContainerCreateBody::default() };
        with_container(container.docker, &container.project.namespace, body, (self.administrator.user, Some(self.administrator.password)), run).await
    }
}

pub(super) fn limits() -> Vec<(&'static str, &'static str)> { MAINTENANCE_SETTINGS.iter().copied().filter(|(name, _)| !matches!(*name, "search_path" | "local_preload_libraries")).collect() }

pub(super) async fn with_container<T>(
    docker: &Docker,
    namespace: &Namespace,
    body: ContainerCreateBody,
    (user, password): (&str, Option<&SecretString>),
    run: impl AsyncFnOnce(Session<'_>) -> Result<T, PostgresError>,
) -> Result<T, PostgresError> {
    let host = HostConfig { shm_size: Some(1 << 30), ..body.host_config.unwrap_or_default() };
    let body = ContainerCreateBody { working_dir: Some(WORKING_DIRECTORY.to_owned()), host_config: Some(host), ..body };
    let container = temporary::Container::start(docker, namespace, body, None).await?;
    let session = Session { docker, container: container.id(), password, user, limits: Limits { within: Duration::MAX, bytes: usize::MAX, .. }, .. };
    let outcome = Box::pin(run(session)).await;
    PostgresError::cleaned(outcome, container.close().await.map_err(PostgresError::from))
}
