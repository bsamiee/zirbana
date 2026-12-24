use core::time::Duration;
use std::io;

use backon::{BackoffBuilder, ExponentialBuilder};
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount, MountType};
use bollard::query_parameters::AttachContainerOptions;
use futures::future::OptionFuture;
use itertools::Itertools;
use secrecy::{ExposeSecret, SecretString};
use tokio::time;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::temporary::Temporary;
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_placement::postgres::PORT;
use zirbana_postgres::tools::{ToolSession, Tools};
use zirbana_state::journal::DatabaseIdentity;

use super::configuration::{ARGUMENT, CONFIG, access};
use super::definition::{DISPOSABLE_SETTINGS, INITDB_ARGS, PASSWORD, USER, VOLUME};
use super::{SERVER_SETTINGS, upload};
use crate::DriverError;
use crate::containers::{read_file, write_file};
use crate::ownership::NAMESPACE;
use crate::services::ServiceTarget;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const WORKING_DIRECTORY: &str = "/tmp";

const APPLYING: &str = r#"applying() {
    for process in /proc/[0-9]*/comm; do
        { read -r name < "$process"; } 2>/dev/null && [ "$name" = pgschema ] && return
    done
    return 1
}"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct PostgresTools<'run> {
    docker: &'run Docker,
    pub(crate) id: &'run str,
    until: Option<time::Instant>,
}

impl<'run> PostgresTools<'run> {
    pub(crate) fn running(docker: &'run Docker, id: &'run str) -> Self { Self { docker, id, until: Some(time::Instant::now() + Limits { .. }.within) } }

    pub(crate) const fn administrator<'session>(&'session self, host: &'session str, database: &'session str, password: &'session SecretString) -> ToolSession<'session, Self> {
        ToolSession::administrator(self, host, PORT.get(), database, password)
    }
}

impl Tools for PostgresTools<'_> {
    type Failure = DriverError;

    async fn run(&self, program: &str, arguments: Vec<String>, environment: Vec<String>, input: Option<&[u8]>) -> Result<Vec<u8>, DriverError> {
        let cmd = core::iter::once(program.to_owned()).chain(arguments).collect();
        let config = ExecConfig { cmd: Some(cmd), env: Some(environment), ..ExecConfig::default() };
        let within = self.until.map_or(Duration::MAX, |until| until.saturating_duration_since(time::Instant::now()));
        Ok(self.docker.capture(self.id, config, input, Limits { within, .. }).await?.success(self.id, program.to_owned())?)
    }

    async fn read(&self, file: &str) -> Result<Option<Vec<u8>>, DriverError> { Ok(read_file(self.docker, self.id, &format!("{WORKING_DIRECTORY}/{file}")).await?) }

    async fn write(&self, file: &str, bytes: &[u8]) -> Result<(), DriverError> { Ok(write_file(self.docker, self.id, &format!("{WORKING_DIRECTORY}/{file}"), USER, bytes).await?) }
}

pub(crate) enum HelperMode<'request> {
    Shadow { password: &'request SecretString, database: &'request str },
    Client(Option<time::Instant>),
    SchemaApply,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [HELPERS]

pub(crate) async fn with_helper<T>(target: ServiceTarget<'_>, mode: HelperMode<'_>, run: impl AsyncFnOnce(PostgresTools<'_>) -> Result<T, DriverError>) -> Result<T, DriverError> {
    let ServiceTarget { docker, project, .. } = target;
    let container = target.container(None)?;
    let missing = |what: &str| DockerError::Missing { subject: format!("{what} of container {container}") };
    let held = docker.api().inspect_container(&container, None).await?;
    let image = held.image.ok_or_else(|| missing("image"))?;
    let network = project.network().name;
    match mode {
        HelperMode::Shadow { password, database } => {
            let command = held.config.and_then(|config| config.cmd).ok_or_else(|| missing("command"))?;
            let uploads =
                if command.iter().any(|word| word == ARGUMENT) { vec![upload(CONFIG, read_file(docker, &container, CONFIG).await?.ok_or_else(|| missing(CONFIG))?), access()] } else { Vec::new() };
            helper(docker, server(image, network, password, database, command, true), &uploads, true, None, run).await
        }
        HelperMode::Client(until) => {
            let cmd = Some(vec!["cat".to_owned()]);
            helper(docker, ContainerCreateBody { cmd, ..helper_body(image, format!("container:{container}"), None) }, &[], false, until, run).await
        }
        HelperMode::SchemaApply => {
            let cmd = Some(vec!["sh".to_owned(), "-c".to_owned(), format!("{APPLYING}\ncat >/dev/null\nwhile applying; do sleep 1; done")]);
            helper(docker, ContainerCreateBody { cmd, ..helper_body(image, network, None) }, &[], false, None, run).await
        }
    }
}

pub(crate) async fn with_restoration<T>(
    docker: &Docker,
    image: &str,
    password: &SecretString,
    until: Option<time::Instant>,
    run: impl AsyncFnOnce(PostgresTools<'_>) -> Result<T, DriverError>,
) -> Result<T, DriverError> {
    helper(docker, server(image.to_owned(), "none".to_owned(), password, "postgres", vec!["postgres".to_owned()], false), &[], true, until, run).await
}

fn server(image: String, network: String, password: &SecretString, database: &str, command: Vec<String>, tmpfs: bool) -> ContainerCreateBody {
    let attached = format!("{APPLYING}\nexec 3<&0\n{{ cat <&3 >/dev/null; while applying; do sleep 1; done; while kill -INT 1; do sleep 1; done; }} &\nexec docker-entrypoint.sh \"$@\" 3<&-");
    let host = format!("listen_addresses={}", core::net::Ipv4Addr::LOCALHOST);
    let settings = core::iter::once(host.as_str()).chain(["archive_mode=off", "ssl=off"]).chain(DISPOSABLE_SETTINGS).flat_map(|setting| ["-c", setting]).map(str::to_owned);
    let (initdb_name, initdb_value) = INITDB_ARGS;
    let mounts = tmpfs.then(|| vec![Mount { target: Some(VOLUME.to_owned()), typ: Some(MountType::TMPFS), ..Mount::default() }]);
    ContainerCreateBody {
        entrypoint: Some(vec!["sh".to_owned(), "-c".to_owned(), attached, "sh".to_owned()]),
        cmd: Some(command.into_iter().chain(settings).collect()),
        env: Some(vec![format!("{PASSWORD}={}", password.expose_secret()), format!("POSTGRES_DB={database}"), format!("{initdb_name}={initdb_value}")]),
        ..helper_body(image, network, mounts)
    }
}

fn helper_body(image: String, network: String, mounts: Option<Vec<Mount>>) -> ContainerCreateBody {
    ContainerCreateBody {
        image: Some(image),
        working_dir: Some(WORKING_DIRECTORY.to_owned()),
        attach_stdin: Some(true),
        open_stdin: Some(true),
        stdin_once: Some(true),
        labels: Some(Project::helper(NAMESPACE).labels()),
        host_config: Some(HostConfig { network_mode: Some(network), mounts, auto_remove: Some(true), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    }
}

async fn helper<T>(
    docker: &Docker,
    body: ContainerCreateBody,
    uploads: &[Upload],
    postgres: bool,
    until: Option<time::Instant>,
    run: impl AsyncFnOnce(PostgresTools<'_>) -> Result<T, DriverError>,
) -> Result<T, DriverError> {
    let container = before(until, Temporary::create(docker, body, None)).await??;
    let id = container.id();
    let mut attachment = None;
    let started = before(until, async {
        OptionFuture::from((!uploads.is_empty()).then(|| docker.upload(id, uploads))).await.transpose()?;
        let options = AttachContainerOptions { stream: true, stdin: true, ..AttachContainerOptions::default() };
        attachment = Some(docker.api().attach_container(id, Some(options)).await?);
        docker.api().start_container(id, None).await?;
        OptionFuture::from(postgres.then(|| wait_for_server(docker, id))).await.transpose()?;
        run(PostgresTools { docker, id, until }).await
    })
    .await;
    let closed = container.close().await;
    drop(attachment);
    match (started.flatten(), closed) {
        (outcome, Ok(())) => outcome,
        (Ok(_), Err(failure)) => Err(failure.into()),
        (Err(source), Err(cleanup)) => Err(DriverError::HelperCleanup { source: Box::new(source), cleanup: Box::new(cleanup) }),
    }
}

async fn before<T>(until: Option<time::Instant>, work: impl Future<Output = T>) -> Result<T, DriverError> {
    match until {
        Some(until) => time::timeout_at(until, work).await.map_err(|elapsed| io::Error::new(io::ErrorKind::TimedOut, elapsed).into()),
        None => Ok(work.await),
    }
}

async fn wait_for_server(docker: &Docker, id: &str) -> Result<(), DriverError> {
    let cmd = ["pg_isready", "-h", "127.0.0.1", "-U", "postgres"].map(str::to_owned).into();
    let config = ExecConfig { cmd: Some(cmd), ..ExecConfig::default() };
    let mut delays = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_secs(1)).with_jitter().without_max_times().build();
    loop {
        match docker.output(id, config.clone()).await {
            Ok(_) => break Ok(()),
            Err(DockerError::Exited { status: 1 | 2, .. }) if let Some(delay) = delays.next() => time::sleep(delay).await,
            Err(failed) => break Err(failed.into()),
        }
    }
}

// --- [IDENTITY]

fn command(database: &str, query: &str) -> ExecConfig {
    let words = ["psql", "-XAt", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", database, "-c", query];
    let options = SERVER_SETTINGS.iter().format_with(" ", |(name, value), out| out(&format_args!("-c {name}={value}")));
    ExecConfig { cmd: Some(words.map(str::to_owned).into()), env: Some(vec![format!("PGOPTIONS={options}")]), ..ExecConfig::default() }
}

pub(crate) async fn database_identity(docker: &Docker, unit: &str, database: &str) -> Result<DatabaseIdentity, DriverError> {
    let query = "SELECT json_build_object('cluster', (pg_control_system()).system_identifier, 'oid', oid::bigint) FROM pg_database WHERE datname = current_database()";
    Ok(zirbana::decoding::read(&docker.output(unit, command(database, query)).await?).map_err(io::Error::other)?)
}

pub(crate) async fn system(docker: &Docker, unit: &str, expected: Option<u64>) -> Result<u64, DriverError> {
    let DatabaseIdentity { cluster, .. } = database_identity(docker, unit, "postgres").await?;
    match expected {
        Some(previous) if previous != cluster => Err(io::Error::other(format!("PostgreSQL {unit} holds cluster {cluster}, expected {previous}")).into()),
        _ => Ok(cluster),
    }
}
