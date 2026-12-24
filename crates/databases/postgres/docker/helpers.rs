use core::iter;
use core::time::Duration;

use backon::{BackoffBuilder, ExponentialBuilder};
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount, MountType};
use bollard::query_parameters::AttachContainerOptions;
use itertools::Itertools;
use secrecy::{ExposeSecret, SecretString};
use tokio::time::sleep;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::{File, Upload};
use zirbana_docker::containers::temporary::Temporary;
use zirbana_docker::projects::Namespace;
use zirbana_docker::{Docker, DockerError, Project};

use super::containers::{CONFIG, DISPOSABLE, HBA, PASSWORD, SERVER_PORT, USER, VOLUME, access, flags};
use super::{FILE_LIMIT, Server};
use crate::connection::{ADMINISTRATOR, MAINTENANCE_SETTINGS};
use crate::errors::PostgresError;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const WORKING_DIRECTORY: &str = "/tmp";

const APPLYING: &str = r#"applying() {
    for process in /proc/[0-9]*/comm; do
        { read -r name < "$process"; } 2>/dev/null && [ "$name" = pgschema ] && return
    done
    return 1
}"#;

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
    pub(super) database: &'request str,
    pub(super) configuration: Vec<u8>,
    pub(super) in_memory: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PROGRAMS]

impl<'run> Helper<'run> {
    pub(super) const fn administrator<'session>(self, host: &'session str, database: &'session str, password: &'session SecretString) -> Session<'session>
    where 'run: 'session {
        Session { helper: self, host, database, user: ADMINISTRATOR, password, settings: MAINTENANCE_SETTINGS }
    }

    pub(super) async fn read(self, file: &str) -> Result<Option<Vec<u8>>, DockerError> { self.docker.read_file(self.id, &format!("{WORKING_DIRECTORY}/{file}"), FILE_LIMIT).await }

    pub(super) async fn write(self, file: &str, content: &[u8]) -> Result<(), DockerError> {
        self.docker.replace_file(self.id, File { path: &format!("{WORKING_DIRECTORY}/{file}"), uid: USER, gid: USER, content, .. }).await
    }
}

impl Session<'_> {
    async fn execute(self, program: &str, arguments: impl Iterator<Item = String>, input: Option<&[u8]>, additional: Option<String>) -> Result<Vec<u8>, PostgresError> {
        let Self { helper: Helper { docker, id }, host, database, user, password, settings } = self;
        let environment = [
            format!("PGHOST={host}"),
            format!("PGPORT={SERVER_PORT}"),
            format!("PGDATABASE={database}"),
            format!("PGUSER={user}"),
            format!("PGPASSWORD={}", password.expose_secret()),
            format!("PGOPTIONS=-c client_encoding=UTF8 {}", options(settings)),
        ];
        let command = iter::once(program.to_owned()).chain(arguments).collect();
        let config = ExecConfig { cmd: Some(command), env: Some(environment.into_iter().chain(additional).collect()), ..ExecConfig::default() };
        Ok(docker.capture(id, config, input, Limits { within: Duration::MAX, .. }).await?.success(id, program.to_owned())?)
    }

    pub(super) async fn run(self, program: &str, arguments: &[&str]) -> Result<Vec<u8>, PostgresError> { self.execute(program, arguments.iter().map(|&word| word.to_owned()), None, None).await }

    pub(super) async fn psql(self, sql: &[u8], arguments: &[&str]) -> Result<Vec<u8>, PostgresError> {
        self.execute("psql", ["-XqAt", "-v", "ON_ERROR_STOP=1"].iter().chain(arguments).map(|&word| word.to_owned()), Some(sql), None).await
    }

    pub(super) async fn pgschema(self, operation: &str, schema: &str, arguments: &[&str], plan_password: Option<&SecretString>) -> Result<Vec<u8>, PostgresError> {
        let port = SERVER_PORT.to_string();
        let target = [operation, "--host", self.host, "--port", &port, "--db", self.database, "--user", self.user, "--sslmode", "disable", "--schema", schema];
        let additional = plan_password.map(|password| format!("PGSCHEMA_PLAN_PASSWORD={}", password.expose_secret()));
        self.execute("pgschema", target.iter().chain(arguments).map(|&word| word.to_owned()), None, additional).await
    }
}

fn options(settings: &[(&str, &str)]) -> impl core::fmt::Display { settings.iter().map(|(name, value)| format!("-c {name}={value}")).join(" ") }

pub(super) async fn query(docker: &Docker, container: &str, database: &str, sql: &str) -> Result<Vec<u8>, PostgresError> {
    let command = ["psql", "-XqAt", "-U", ADMINISTRATOR, "-d", database, "-v", "ON_ERROR_STOP=1"].map(str::to_owned).into();
    let environment = vec![format!("PGOPTIONS={} -c session_preload_libraries=", options(MAINTENANCE_SETTINGS))];
    let config = ExecConfig { cmd: Some(command), env: Some(environment), ..ExecConfig::default() };
    Ok(docker.capture(container, config, Some(sql.as_bytes()), Limits { .. }).await?.success(container, "psql".to_owned())?)
}

// --- [CONTAINERS]

impl Server<'_> {
    async fn image(&self) -> Result<String, DockerError> {
        let container = self.container();
        self.docker.container(&container).await?.and_then(|held| held.image).ok_or_else(|| DockerError::Missing { subject: format!("image of container {container}") })
    }

    pub(super) async fn with_client<T>(&self, run: impl AsyncFnOnce(Helper<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let network = format!("container:{}", self.container());
        let body = ContainerCreateBody { cmd: Some(vec!["cat".to_owned()]), ..body(&self.project.namespace, self.image().await?, network, None) };
        attached(self.docker, body, &[], false, run).await
    }

    pub(super) async fn with_schema_client<T>(&self, run: impl AsyncFnOnce(Helper<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let wait = format!("{APPLYING}\ncat >/dev/null\nwhile applying; do sleep 1; done");
        let command = ["sh".to_owned(), "-c".to_owned(), wait];
        let body = ContainerCreateBody { cmd: Some(command.into()), ..body(&self.project.namespace, self.image().await?, self.project.network().name, None) };
        attached(self.docker, body, &[], false, run).await
    }

    pub(super) async fn with_shadow<T>(&self, database: &str, password: &SecretString, run: impl AsyncFnOnce(Helper<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let container = self.container();
        let configuration = self.docker.read_file(&container, CONFIG, FILE_LIMIT).await?.ok_or_else(|| DockerError::Missing { subject: format!("{CONFIG} of container {container}") })?;
        let shadow = Disposable { image: self.image().await?, network: self.project.network().name, password, database, configuration, in_memory: true };
        with_disposable(self.docker, &self.project.namespace, shadow, run).await
    }
}

pub(super) async fn with_disposable<T>(
    docker: &Docker,
    namespace: &Namespace,
    Disposable { image, network, password, database, configuration, in_memory }: Disposable<'_>,
    run: impl AsyncFnOnce(Helper<'_>) -> Result<T, PostgresError>,
) -> Result<T, PostgresError> {
    let start = format!("{APPLYING}\nexec 3<&0\n{{ cat <&3 >/dev/null; while applying; do sleep 1; done; while kill -INT 1; do sleep 1; done; }} &\nexec docker-entrypoint.sh \"$@\" 3<&-");
    let [config_file, hba_file] = [("config_file", CONFIG), ("hba_file", HBA)].map(|(setting, path)| format!("{setting}={path}"));
    let settings = [config_file.as_str(), &hba_file, "listen_addresses=127.0.0.1", "archive_mode=off", "ssl=off", "cron.launch_active_jobs=off"];
    let mounts = in_memory.then(|| vec![Mount { target: Some(VOLUME.to_owned()), typ: Some(MountType::TMPFS), ..Mount::default() }]);
    let body = ContainerCreateBody {
        entrypoint: Some(vec!["sh".to_owned(), "-c".to_owned(), start, "sh".to_owned()]),
        cmd: Some(iter::once("postgres".to_owned()).chain(flags(settings.into_iter().chain(DISPOSABLE))).collect()),
        env: Some(vec![format!("{PASSWORD}={}", password.expose_secret()), format!("POSTGRES_DB={database}"), "POSTGRES_INITDB_ARGS=--no-sync".to_owned()]),
        ..body(namespace, image, network, mounts)
    };
    let uploads = [Upload { path: CONFIG.to_owned(), uid: USER, gid: USER, bytes: configuration.into(), .. }, access()];
    attached(docker, body, &uploads, true, run).await
}

fn body(namespace: &Namespace, image: String, network: String, mounts: Option<Vec<Mount>>) -> ContainerCreateBody {
    ContainerCreateBody {
        image: Some(image),
        working_dir: Some(WORKING_DIRECTORY.to_owned()),
        attach_stdin: Some(true),
        open_stdin: Some(true),
        stdin_once: Some(true),
        labels: Some(Project::helper(namespace.clone()).labels()),
        host_config: Some(HostConfig { network_mode: Some(network), mounts, shm_size: Some(1 << 30), auto_remove: Some(true), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    }
}

async fn attached<T>(docker: &Docker, body: ContainerCreateBody, uploads: &[Upload], is_server: bool, run: impl AsyncFnOnce(Helper<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
    let container = Temporary::create(docker, body, None).await?;
    let id = container.id();
    let mut attachment = None;
    let outcome = async {
        docker.upload(id, uploads).await?;
        let options = AttachContainerOptions { stream: true, stdin: true, ..AttachContainerOptions::default() };
        attachment = Some(docker.api().attach_container(id, Some(options)).await.map_err(DockerError::from)?);
        docker.api().start_container(id, None).await.map_err(DockerError::from)?;
        if is_server {
            wait_for_server(docker, id).await?;
        }
        run(Helper { docker, id }).await
    }
    .await;
    let closed = container.close().await.map_err(PostgresError::from);
    drop(attachment);
    PostgresError::cleaned(outcome, closed)
}

async fn wait_for_server(docker: &Docker, id: &str) -> Result<(), DockerError> {
    let config = ExecConfig { cmd: Some(["pg_isready", "-h", "127.0.0.1", "-U", ADMINISTRATOR].map(str::to_owned).into()), ..ExecConfig::default() };
    let mut delays = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_secs(1)).with_jitter().without_max_times().build();
    loop {
        match docker.output(id, config.clone()).await {
            Err(DockerError::Exited { status: 1 | 2, .. }) if let Some(delay) = delays.next() => sleep(delay).await,
            answered => break answered.map(drop),
        }
    }
}
