use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use backon::{BackoffBuilder, ExponentialBuilder};
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount};
use bollard::query_parameters::AttachContainerOptions;
use itertools::Itertools;
use rand::distr::{Alphanumeric, SampleString};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretString};
use tokio::time::sleep;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::temporary::Temporary;
use zirbana_docker::projects::Namespace;
use zirbana_docker::{Docker, DockerError, Project};

use super::containers::{self, SERVER_PORT, SETTINGS_FILE};
use crate::connection::{ADMINISTRATOR, MAINTENANCE_SETTINGS};
use crate::errors::PostgresError;
use crate::replica::Replica;
use crate::schema::changes::Catalog;
use crate::server::Server;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const WORKING_DIRECTORY: &str = "/tmp";

const PROGRAM_SETTINGS: [(&str, &str); MAINTENANCE_SETTINGS.len() + 1] = {
    let mut settings = [("event_triggers", "off"); MAINTENANCE_SETTINGS.len() + 1];
    let (stated, _) = settings.split_at_mut(MAINTENANCE_SETTINGS.len());
    stated.copy_from_slice(MAINTENANCE_SETTINGS);
    settings
};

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
    pub(super) const fn administrator<'session>(self, host: &'session str, database: &'session str, password: &'session SecretString) -> Session<'session>
    where 'run: 'session {
        Session { helper: self, host, database, user: ADMINISTRATOR, password, settings: &PROGRAM_SETTINGS }
    }
}

impl Session<'_> {
    async fn execute(self, program: &str, arguments: impl Iterator<Item = String>, input: Option<&[u8]>) -> Result<Vec<u8>, PostgresError> {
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
        let config = ExecConfig { cmd: Some(command), env: Some(environment.into()), ..ExecConfig::default() };
        Ok(docker.capture(id, config, input, Limits { within: Duration::MAX, .. }).await?.success(id, program.to_owned())?)
    }

    pub(super) async fn run(self, program: &str, arguments: &[&str]) -> Result<Vec<u8>, PostgresError> { self.execute(program, arguments.iter().map(|&word| word.to_owned()), None).await }

    pub(super) async fn feed(self, program: &str, arguments: &[&str], input: &[u8]) -> Result<Vec<u8>, PostgresError> { self.execute(program, arguments.iter().map(|&word| word.to_owned()), Some(input)).await }

    pub(super) async fn psql(self, sql: &[u8], arguments: &[&str]) -> Result<Vec<u8>, PostgresError> {
        self.execute("psql", ["-XqAt", "-v", "ON_ERROR_STOP=1"].iter().chain(arguments).map(|&word| word.to_owned()), Some(sql)).await
    }
}

pub(super) fn draw() -> SecretString { Alphanumeric.sample_string(&mut UnwrapErr(SysRng), 32).into() }

fn literal(text: &str) -> String { format!("'{}'", text.replace('\'', "''")) }

fn options(settings: &[(&str, &str)]) -> impl core::fmt::Display { settings.iter().map(|(name, value)| format!("-c {name}={value}")).join(" ") }

pub(super) async fn query(docker: &Docker, container: &str, database: &str, sql: &str) -> Result<Vec<u8>, PostgresError> {
    let command = ["psql", "-XqAt", "-U", ADMINISTRATOR, "-d", database, "-v", "ON_ERROR_STOP=1"].map(str::to_owned).into();
    let environment = vec![format!("PGOPTIONS={} -c session_preload_libraries=", options(MAINTENANCE_SETTINGS))];
    let config = ExecConfig { cmd: Some(command), env: Some(environment), ..ExecConfig::default() };
    Ok(docker.capture(container, config, Some(sql.as_bytes()), Limits { .. }).await?.success(container, "psql".to_owned())?)
}

// --- [CONTAINERS]

impl Server<'_> {
    pub(super) async fn with_client<T>(&self, run: impl AsyncFnOnce(Helper<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let container = self.container()?;
        let network = format!("container:{}", container.unit());
        let body = ContainerCreateBody { cmd: Some(vec!["cat".to_owned()]), ..body(&container.project.namespace, container.image().await?, network, None) };
        attached(container.docker, body, &[], false, run).await
    }

    pub(crate) async fn declared(&self, (database, owner): (&str, &str), files: &[(PathBuf, Vec<u8>)]) -> Result<Catalog, PostgresError> {
        let text = |(file, bytes): &(PathBuf, Vec<u8>)| String::from_utf8(bytes.clone()).map_err(|source| PostgresError::refused(format_args!("SQL file `{}`", file.display()), source.utf8_error()));
        let texts = files.iter().map(text).collect::<Result<Vec<_>, _>>()?;
        let (container, password, fence) = (self.container()?, draw(), draw());
        let fence = fence.expose_secret();
        let (replica, settings) = self.endpoints.with_session(database, async |connection| Ok((Replica::read(&mut *connection).await?, SETTINGS_FILE.stated(connection).await?))).await?;
        let shadow = Disposable { image: container.image().await?, network: container.project.network().name, password: &password, settings: &settings, in_memory: true };
        let declare = async |helper: Helper<'_>| {
            let scratch = replica.install(helper.administrator("127.0.0.1", ADMINISTRATOR, &password), database, &BTreeSet::new()).await?;
            let login = b"\\getenv password PGPASSWORD\nALTER ROLE :\"owner\" LOGIN PASSWORD :'password' CONNECTION LIMIT -1;";
            scratch.psql(login, &["-v", &format!("owner={owner}")]).await?;
            let limits = MAINTENANCE_SETTINGS.iter().copied().filter(|(name, _)| !matches!(*name, "search_path" | "local_preload_libraries")).collect::<Vec<_>>();
            let declaration = format!("\\restrict {fence}\nBEGIN;\n{}\nCOMMIT;\n\\unrestrict {fence}\n", texts.join("\n"));
            Session { user: owner, settings: &limits, ..scratch }.psql(declaration.as_bytes(), &[]).await?;
            let reserved = self.reserved_schemas.iter().format_with(",", |name, out| out(&format_args!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))));
            let query = format!("SET search_path = '';\n{}\n\\bind :reserved \\g\n", Catalog::QUERY.replace("$2", "NULL"));
            PostgresError::decode("psql", &scratch.psql(query.as_bytes(), &["-v", &format!("reserved={{{reserved}}}")]).await?)
        };
        with_disposable(container.docker, &container.project.namespace, shadow, declare).await
    }
}

impl Replica {
    pub(super) async fn install<'session>(&self, administrator: Session<'session>, target: &'session str, held: &BTreeSet<String>) -> Result<Session<'session>, PostgresError> {
        let missing = || self.roles.iter().filter(|(name, _)| !held.contains(*name)).map(|(_, role)| role);
        let roles = missing().map(|role| &role.create).chain(missing().flat_map(|role| &role.finish)).format_with("", |statement, out| out(&format_args!("{statement};\n")));
        let created = format!("{roles}SELECT format({}, :'target') \\gexec\n", literal(&self.create));
        administrator.psql(created.as_bytes(), &["-v", &format!("target={target}")]).await?;
        let restored = Session { database: target, ..administrator };
        restored.psql(self.prepare.iter().format_with("", |statement, out| out(&format_args!("{statement};\n"))).to_string().as_bytes(), &[]).await?;
        Ok(restored)
    }
}

pub(super) async fn with_disposable<T>(
    docker: &Docker,
    namespace: &Namespace,
    Disposable { image, network, password, settings, in_memory }: Disposable<'_>,
    run: impl AsyncFnOnce(Helper<'_>) -> Result<T, PostgresError>,
) -> Result<T, PostgresError> {
    let start = "exec 3<&0\n{ cat <&3 >/dev/null; while kill -INT 1; do sleep 1; done; } &\nexec docker-entrypoint.sh \"$@\" 3<&-".to_owned();
    let isolated = ["listen_addresses=127.0.0.1", "archive_mode=off", "ssl=off", "cron.launch_active_jobs=off"];
    let (server, uploads) = containers::server(password, settings, 1 << 30, Some(&isolated));
    let mounts = server.host_config.and_then(|host| host.mounts).filter(|_| in_memory);
    let body = ContainerCreateBody { entrypoint: Some(vec!["sh".to_owned(), "-c".to_owned(), start, "sh".to_owned()]), cmd: server.cmd, env: server.env, ..body(namespace, image, network, mounts) };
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
