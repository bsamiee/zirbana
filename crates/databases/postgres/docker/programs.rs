use core::{future::ready, iter, time::Duration};
use std::collections::BTreeMap;

use bollard::container::LogOutput;
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig};
use futures::{TryStreamExt, future::BoxFuture};
use itertools::Itertools;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde_json::Deserializer;
use tokio::io::AsyncWriteExt;
use url::Host;
use zirbana_docker::containers::{attachment::Attached, exec::Limits, temporary};
use zirbana_docker::{Docker, DockerError, ProjectClient};
use zirbana_terminal::capture::Capture;
use zirbana_terminal::process::{CommandError, CommandOutput, ExitStatus};

use super::Instance;
use super::containers::{DATA_DIRECTORY, READY, Storage, server, upload};
use crate::connection::Connection;
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, PORT};
use crate::server::{LOGIN_SETTINGS, SESSION_SETTINGS};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const WORKING_DIRECTORY: &str = "/tmp";

const AS_SERVER: &str = r#"install --directory --owner=postgres --group=postgres --mode=0700 "$PGDATA" /run/postgresql; exec gosu postgres "$@""#;

pub(super) const ISOLATION: [(&str, &str); 11] = [
    ("listen_addresses", "127.0.0.1"),
    ("synchronous_standby_names", ""),
    ("synchronized_standby_slots", ""),
    ("recovery_min_apply_delay", "0"),
    ("archive_mode", "off"),
    ("autovacuum", "off"),
    ("ssl", "off"),
    ("cron.launch_active_jobs", "off"),
    ("max_logical_replication_workers", "0"),
    ("shared_buffers", "128MB"),
    ("huge_pages", "off"),
];

const AUTHORITY: &str = "/tmp/authority.pem";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rights {
    Superuser,
    Administrator,
}

impl Rights {
    const fn settings(self) -> &'static [&'static [(&'static str, &'static str)]] {
        match self {
            Self::Superuser => &[SESSION_SETTINGS, LOGIN_SETTINGS, &[("event_triggers", "off"), ("session_preload_libraries", ""), ("role", ADMINISTRATOR)]],
            Self::Administrator => &[SESSION_SETTINGS, LOGIN_SETTINGS, &[("row_security", "off")]],
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Session<'run> {
    pub(super) docker: &'run Docker,
    pub(super) container: &'run str,
    pub(super) server: Option<&'run Connection<'run>> = None,
    pub(super) rights: Rights = Rights::Superuser,
    pub(super) database: &'run str = ADMINISTRATOR,
    pub(super) user: &'run str = ADMINISTRATOR,
    pub(super) settings: &'run [&'run [(&'run str, &'run str)]] = Rights::Superuser.settings(),
    pub(super) limits: Limits = Limits { .. },
}

#[derive(Debug, Clone, Copy)]
pub struct OfflineServer<'run> {
    pub(super) session: Session<'run>,
}

impl OfflineServer<'_> {
    pub async fn read<T: DeserializeOwned>(&self, database: &str, sql: &str) -> Result<Vec<T>, PostgresError> { Session { database, ..self.session }.read_lines(sql.as_bytes(), &[]).await }

    pub async fn databases(&self) -> Result<Vec<String>, PostgresError> { self.read(ADMINISTRATOR, "SELECT to_jsonb(datname::text) FROM pg_database WHERE datallowconn ORDER BY datname").await }
}

impl Session<'_> {
    pub(super) fn command(self, program: &str, arguments: &[&str]) -> ExecConfig {
        let Self { server, database, user, settings, .. } = self;
        let options = iter::once(&("client_encoding", "UTF8")).chain(settings.iter().copied().flatten()).map(|(name, value)| format!("-c {name}={value}")).join(" ");
        let environment = [format!("PGDATABASE={database}"), format!("PGUSER={user}"), format!("PGOPTIONS={options}")];
        let reaching = server.map_or_else(|| vec![format!("PGPORT={PORT}")], Connection::environment);
        let command = iter::once(&program).chain(arguments).map(|&word| word.to_owned()).collect();
        ExecConfig { cmd: Some(command), env: Some(environment.into_iter().chain(reaching).collect()), ..ExecConfig::default() }
    }

    pub(super) async fn run(self, program: &str, arguments: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, PostgresError> {
        let Self { docker, container, limits, .. } = self;
        Ok(docker.capture(container, self.command(program, arguments), input, limits).await?.success(program).map_err(DockerError::exited(container))?)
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

    pub(super) async fn pipe(self, (sender, sent): (&str, &[&str]), receiver: Session<'_>, (program, arguments): (&str, &[&str])) -> Result<(), PostgresError> {
        let ended = async |session: Session<'_>, program: &str, id: &str, errors: Capture| {
            let output = CommandOutput { status: ExitStatus::Exited(session.docker.exit_status(id).await?), stdout: Vec::new(), stderr: errors.finish().into() };
            output.success(program).map(drop).map_err(DockerError::exited(session.container))
        };
        let Attached { id: sending, output, input: _idle } = self.docker.attach_exec(self.container, self.command(sender, sent)).await?;
        let receiving = receiver.docker.attach_exec(receiver.container, ExecConfig { attach_stdin: Some(true), ..receiver.command(program, arguments) });
        let Attached { id: receiving, output: answers, input } = receiving.await?;
        let forwarding = async {
            let forwarded = output.map_err(DockerError::from).try_fold((input, Capture::default()), async |(mut input, mut errors), frame| {
                match frame {
                    LogOutput::StdErr { message } => errors.push(&message),
                    frame => input.write_all(frame.as_ref()).await?,
                }
                Ok((input, errors))
            });
            let (mut input, errors) = forwarded.await?;
            input.shutdown().await?;
            Ok::<_, DockerError>(errors)
        };
        let answering = answers.map_err(DockerError::from).try_fold(Capture::default(), |mut errors, frame| {
            errors.push(frame.as_ref());
            ready(Ok(errors))
        });
        let (forwarded, answered) = tokio::join!(forwarding, answering);
        ended(receiver, program, &receiving, answered?).await?;
        Ok(ended(self, sender, &sending, forwarded?).await?)
    }

    pub(super) async fn write_data(self, command: &[&str]) -> Result<Vec<u8>, PostgresError> { self.run("sh", &[&["-ec", AS_SERVER, "sh"], command].concat(), None).await }
}

pub(super) struct Postmaster<'run> {
    session: Session<'run>,
    exit: BoxFuture<'run, Result<CommandOutput, DockerError>>,
}

impl<'run> Postmaster<'run> {
    pub(super) async fn start(session: Session<'run>, command: &[String], within: Duration) -> Result<Self, PostgresError> {
        const ANSWERS: &str = "until pg_isready --quiet; do [ $? -le 2 ] || exit; sleep 0.02; done";
        let Session { docker, container, .. } = session;
        let command = ["sh", "-ec", AS_SERVER, "sh"].map(str::to_owned).into_iter().chain(command.iter().cloned()).collect();
        let config = ExecConfig { cmd: Some(command), ..ExecConfig::default() };
        let mut postmaster = Self { session, exit: Box::pin(docker.capture(container, config, None, Limits { within: Duration::MAX, .. })) };
        let ready = async |session: Session<'_>| Session { limits: Limits { within, .. }, ..session }.run("sh", &["-c", ANSWERS], None).await;
        postmaster.during(ready).await.map(|_| postmaster)
    }

    pub(super) async fn during<T>(&mut self, work: impl AsyncFnOnce(Session<'run>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        tokio::select! {
            biased;
            ended = &mut self.exit => {
                let CommandOutput { status, stderr, .. } = ended?;
                let ended = CommandError { command: "postgres".to_owned(), status, diagnostic: String::from_utf8_lossy_owned(stderr) };
                Err(DockerError::exited(self.session.container)(ended).into())
            }
            outcome = work(self.session) => outcome,
        }
    }

    pub(super) async fn stop(self) -> Result<(), PostgresError> {
        let Self { session, exit } = self;
        session.write_data(&["pg_ctl", "stop", "--mode=fast", "--no-wait"]).await?;
        Ok(exit.await?.success("postgres").map(drop).map_err(DockerError::exited(session.container))?)
    }
}

pub(super) struct TemporaryServer<'request> {
    pub(super) image: &'request str,
    pub(super) settings: &'request BTreeMap<String, String>,
    pub(super) storage: Storage,
}

impl TemporaryServer<'_> {
    pub(super) async fn with_server<T>(self, docker: &ProjectClient, run: impl AsyncFnOnce(Session<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let Self { image, settings, storage } = self;
        let (command, uploads) = server(DATA_DIRECTORY, settings, None, &[storage.settings(), &ISOLATION].concat());
        let host = HostConfig { network_mode: Some("none".to_owned()), mounts: storage.mount(None), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(image.to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
        let running = async |session: Session<'_>| {
            docker.upload(session.container, &uploads).await?;
            session.write_data(&["initdb", "--username", ADMINISTRATOR, "--auth=trust", "--no-sync"]).await?;
            Postmaster::start(session, &command, READY).await?.during(run).await
        };
        with_container(docker, body, (ADMINISTRATOR, None), running).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Instance<'_> {
    pub(super) async fn with_client<T>(&self, run: impl AsyncFnOnce(Session<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let container = self.container;
        let host = HostConfig { network_mode: Some(format!("container:{}", container.primary_name())), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(container.docker.image_of(&container.primary_name()).await?.id.to_string()), host_config: Some(host), ..ContainerCreateBody::default() };
        with_container(container.docker, body, (self.administrator.user, Some(self.administrator.password)), run).await
    }
}

impl Connection<'_> {
    pub(super) async fn with_client<T>(&self, docker: &ProjectClient, image: String, run: impl AsyncFnOnce(Session<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let server = Connection { address: self.address.filter(|address| !address.ip().is_loopback()), ..*self };
        let authority = Vec::from_iter(server.tls.authority().map(|authority| upload(AUTHORITY, authority)));
        let running = async |session: Session<'_>| {
            docker.upload(session.container, &authority).await?;
            let rights = Rights::Administrator;
            run(Session { server: Some(&server), rights, database: server.database, user: server.user, settings: rights.settings(), ..session }).await
        };
        with_container(docker, ContainerCreateBody { image: Some(image), ..ContainerCreateBody::default() }, (ADMINISTRATOR, None), running).await
    }

    fn environment(&self) -> Vec<String> {
        let host = match self.host {
            Host::Ipv6(address) => address.to_string(),
            Host::Domain(_) | Host::Ipv4(_) => self.host.to_string(),
        };
        let required = [("PGHOST", host), ("PGPORT", self.reached_port().to_string()), ("PGPASSWORD", self.password.expose_secret().to_owned()), ("PGSSLMODE", self.tls.ssl_mode().to_owned())];
        let optional = [("PGHOSTADDR", self.address.map(|address| address.ip().to_string())), ("PGSSLROOTCERT", self.tls.roots(AUTHORITY).map(str::to_owned))];
        let variables = required.into_iter().chain(optional.into_iter().filter_map(|(name, value)| Some((name, value?))));
        variables.map(|(name, value)| format!("{name}={value}")).collect()
    }
}

pub(super) fn limits() -> Vec<(&'static str, &'static str)> {
    SESSION_SETTINGS.iter().chain(LOGIN_SETTINGS).copied().filter(|(name, _)| !matches!(*name, "search_path" | "local_preload_libraries")).collect()
}

pub(super) async fn with_container<T>(
    docker: &ProjectClient,
    body: ContainerCreateBody,
    (user, password): (&str, Option<&SecretString>),
    run: impl AsyncFnOnce(Session<'_>) -> Result<T, PostgresError>,
) -> Result<T, PostgresError> {
    let host = HostConfig { shm_size: Some(1 << 30), ..body.host_config.unwrap_or_default() };
    let body = ContainerCreateBody { working_dir: Some(WORKING_DIRECTORY.to_owned()), host_config: Some(host), ..body };
    let container = temporary::Container::start(docker, body, None).await?;
    let server = password.map(|password| Connection { port: PORT, user, password, .. });
    let session = Session { docker, container: container.id(), server: server.as_ref(), user, limits: Limits { within: Duration::MAX, bytes: usize::MAX, .. }, .. };
    let outcome = Box::pin(run(session)).await;
    PostgresError::cleaned(outcome, container.close().await.map_err(PostgresError::from))
}
