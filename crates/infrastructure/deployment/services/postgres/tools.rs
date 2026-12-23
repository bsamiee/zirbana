use core::time::Duration;
use std::io;

use backon::{BackoffBuilder, ExponentialBuilder};
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig};
use bollard::query_parameters::AttachContainerOptions;
use secrecy::{ExposeSecret, SecretString};
use tokio::time;
use zirbana::names::Name;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::temporary::Temporary;
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_placement::catalog::postgres::PORT;
use zirbana_postgres::tools::{ToolSession, Tools};

use crate::DriverError;
use crate::containers::{read_file, write_file};
use crate::ownership::NAMESPACE;
use crate::services::definitions::postgres::{PASSWORD, USER};

// --- [VALUES] --------------------------------------------------------------------------

const HELPER_LIMIT: Duration = Duration::from_mins(5);

pub(crate) const WORKING_DIRECTORY: &str = "/tmp";

const WHILE_ATTACHED: &str = r#"exec 3<&0
{ cat <&3 >/dev/null; while kill -INT 1; do sleep 1; done; } &
exec docker-entrypoint.sh "$@" 3<&-"#;

const UNTIL_APPLIED: &str = r#"idle=0
while [ "$idle" -lt 2 ]; do
    sleep "$1"
    idle=$((idle + 1))
    for process in /proc/[0-9]*/comm; do
        { read -r name < "$process"; } 2>/dev/null && [ "$name" = pgschema ] && idle=0
    done
done"#;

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

pub(crate) async fn with_helper<T>(
    docker: &Docker,
    project: &Project,
    instance: &Name,
    mode: HelperMode<'_>,
    run: impl AsyncFnOnce(PostgresTools<'_>) -> Result<T, DriverError>,
) -> Result<T, DriverError> {
    let container = crate::ownership::unit(project, instance, None).map_err(zirbana_placement::PlanError::from)?;
    let target = docker.api().inspect_container(&container, None).await?;
    let image = target.image.ok_or_else(|| io::Error::other(format!("missing PostgreSQL image for {container}")))?;
    let endpoint = project.network().name;
    match mode {
        HelperMode::Shadow { password, database } => {
            let command = target.config.and_then(|config| config.cmd).ok_or_else(|| io::Error::other(format!("missing PostgreSQL server command for {container}")))?;
            let uploads = if command.contains(&super::argument()) {
                let config = read_file(docker, &container, super::CONFIG).await?.ok_or_else(|| io::Error::other(format!("missing PostgreSQL configuration for {container}")))?;
                vec![super::upload(config), super::access()]
            } else {
                Vec::new()
            };
            helper(docker, server(image, endpoint, password, database, command), &uploads, true, Some(time::Instant::now() + HELPER_LIMIT), run).await
        }
        HelperMode::Client(until) => {
            let cmd = Some(vec!["cat".to_owned()]);
            helper(docker, attached(ContainerCreateBody { cmd, ..helper_body(image, format!("container:{container}")) }), &[], false, until, run).await
        }
        HelperMode::SchemaApply => {
            let cmd = Some(["sh", "-c", UNTIL_APPLIED, "sh", &(HELPER_LIMIT / 2).as_secs().to_string()].map(str::to_owned).into());
            helper(docker, ContainerCreateBody { cmd, ..helper_body(image, endpoint) }, &[], false, None, run).await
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
    helper(docker, server(image.to_owned(), "none".to_owned(), password, "postgres", vec!["postgres".to_owned()]), &[], true, until, run).await
}

fn server(image: String, network: String, password: &SecretString, database: &str, command: Vec<String>) -> ContainerCreateBody {
    let host = format!("listen_addresses={}", core::net::Ipv4Addr::LOCALHOST);
    attached(ContainerCreateBody {
        entrypoint: Some(["sh", "-c", WHILE_ATTACHED, "sh"].map(str::to_owned).into()),
        cmd: Some(command.into_iter().chain(["-c", &host, "-c", "archive_mode=off", "-c", "ssl=off"].map(str::to_owned)).collect()),
        env: Some(vec![format!("{PASSWORD}={}", password.expose_secret()), format!("POSTGRES_DB={database}")]),
        ..helper_body(image, network)
    })
}

fn attached(body: ContainerCreateBody) -> ContainerCreateBody { ContainerCreateBody { attach_stdin: Some(true), open_stdin: Some(true), stdin_once: Some(true), ..body } }

fn helper_body(image: String, network: String) -> ContainerCreateBody {
    ContainerCreateBody {
        image: Some(image),
        working_dir: Some(WORKING_DIRECTORY.to_owned()),
        labels: Some(Project::helper(NAMESPACE).labels()),
        host_config: Some(HostConfig { network_mode: Some(network), auto_remove: Some(true), ..HostConfig::default() }),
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
    let held = body.attach_stdin == Some(true);
    let container = before(until, Temporary::create(docker, body, None)).await??;
    let id = container.id();
    let mut attachment = None;
    let started = before(until, async {
        futures::future::OptionFuture::from((!uploads.is_empty()).then(|| docker.upload(id, uploads))).await.transpose()?;
        let options = || AttachContainerOptions { stream: true, stdin: true, ..AttachContainerOptions::default() };
        attachment = futures::future::OptionFuture::from(held.then(|| docker.api().attach_container(id, Some(options())))).await.transpose()?;
        docker.api().start_container(id, None).await?;
        futures::future::OptionFuture::from(postgres.then(|| wait_for_server(docker, id))).await.transpose()?;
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
