use core::future::ready;
use core::num::NonZero;
use core::pin::{Pin, pin};
use core::time::Duration;
use std::collections::HashMap;

use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::exec::{CreateExecResults, StartExecOptions, StartExecResults};
use bollard::models::{ContainerState, ExecConfig, ExecInspectResponse, HostConfig};
use bollard::query_parameters::{EventsOptions, LogsOptions, WaitContainerOptions};
use futures::future::{self, Either, OptionFuture};
use futures::{Stream, TryStreamExt};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::process::{CommandOutput, ExitStatus, is_closed, line};

use crate::client::{Docker, within};
use crate::containers::is_active;
use crate::errors::DockerError;
use crate::projects::Namespace;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub within: Duration = Duration::from_mins(2),
    pub bytes: usize = 16 * 1024 * 1024,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exit {
    pub status: u32,
    pub cause: Option<ExitCause>,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum ExitCause {
    #[display("it ran out of memory")]
    OutOfMemory,
    #[display("{_0}")]
    Engine(String),
}

impl ExitCause {
    fn engine(stated: Option<String>) -> Option<Self> { stated.filter(|error| !error.is_empty()).map(Self::Engine) }
}

impl From<&ContainerState> for Exit {
    fn from(state: &ContainerState) -> Self {
        let killed = (state.oom_killed == Some(true)).then_some(ExitCause::OutOfMemory);
        Self { status: state.exit_code.map_or_default(code), cause: killed.or_else(|| ExitCause::engine(state.error.clone())) }
    }
}

#[derive(derive_more::Debug)]
pub struct Attached {
    pub id: String,
    #[debug(skip)]
    pub input: Pin<Box<dyn AsyncWrite + Send>>,
    #[debug(skip)]
    pub output: Pin<Box<dyn Stream<Item = Result<LogOutput, Error>> + Send>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn output(&self, container: &str, config: ExecConfig) -> Result<Vec<u8>, DockerError> {
        let command = line(config.cmd.iter().flatten());
        self.capture(container, config, None, Limits { .. }).await?.success(|| command).map_err(DockerError::exited(container))
    }

    pub async fn attach_exec(&self, container: &str, config: ExecConfig) -> Result<Attached, DockerError> {
        let tty = config.tty.unwrap_or_default();
        let config = ExecConfig { attach_stdout: Some(true), attach_stderr: Some(true), ..config };
        let CreateExecResults { id } = self.api().create_exec(container, config).await?;
        match self.api().start_exec(&id, Some(StartExecOptions { tty, ..StartExecOptions::default() })).await? {
            StartExecResults::Attached { input, output } => Ok(Attached { id, input, output }),
            StartExecResults::Detached => Err(DockerError::missing(id)),
        }
    }

    pub async fn capture(&self, container: &str, config: ExecConfig, stdin: Option<&[u8]>, limits: Limits) -> Result<CommandOutput, DockerError> {
        let stdin = stdin.filter(|bytes| !bytes.is_empty());
        let capturing = async {
            let Attached { id, output, mut input } = self.attach_exec(container, ExecConfig { attach_stdin: Some(stdin.is_some()), ..config }).await?;
            let writing = OptionFuture::from(stdin.map(async |bytes| {
                input.write_all(bytes).await?;
                input.shutdown().await
            }));
            let (mut stdout, mut stderr) = (Vec::new(), Capture::default());
            let reading = output.map_err(DockerError::from).try_for_each(|frame| {
                match frame {
                    LogOutput::StdErr { message } => stderr.push(&message),
                    frame => stdout.extend(frame.into_bytes()),
                }
                ready((stdout.len() <= limits.bytes).ok_or_else(|| DockerError::OutputLimit { container: container.to_owned(), limit: limits.bytes }))
            });
            let written = match future::select(pin!(reading), pin!(writing)).await {
                Either::Left((read, writing)) => {
                    read?;
                    writing.await
                }
                Either::Right((written, reading)) => reading.await.map(|()| written)?,
            };
            match (self.exit_status(&id).await?, written) {
                (0, Some(Err(failure))) if !is_closed(&failure) => Err(DockerError::from(failure)),
                (status, _) => Ok(CommandOutput { status: ExitStatus::Exited(status), stdout, stderr: stderr.finish().into() }),
            }
        };
        within(limits.within, container, Box::pin(capturing)).await
    }

    pub async fn exit_status(&self, id: &str) -> Result<u32, DockerError> {
        match self.api().inspect_exec(id).await? {
            ExecInspectResponse { running: Some(false), exit_code: Some(status), .. } => Ok(code(status)),
            ExecInspectResponse { running: Some(true), .. } => {
                let filters = HashMap::from([("event".to_owned(), vec!["exec_die".to_owned()]), ("label".to_owned(), vec![format!("execID={id}")])]);
                let options = EventsOptions { since: Some("0".to_owned()), filters: Some(filters), ..EventsOptions::default() };
                let ended = pin!(self.api().events(Some(options))).try_next().await?;
                let status = ended.and_then(|event| event.actor?.attributes?.get("exitCode")?.parse().ok());
                status.ok_or_else(|| DockerError::missing(format!("exit status of command {id}")))
            }
            _ => Err(DockerError::missing(format!("exit status of command {id}"))),
        }
    }

    pub async fn end_exec(&self, namespace: &Namespace, id: &str) -> Result<u32, DockerError> {
        const GRACE: Duration = Duration::from_secs(10);
        let ended_by = async |signal: &str| {
            let ExecInspectResponse { running: Some(true), pid: Some(leader), container_id: Some(container), .. } = self.api().inspect_exec(id).await? else {
                return self.exit_status(id).await.map(Some);
            };
            let host = HostConfig {
                pid_mode: Some("host".to_owned()),
                userns_mode: Some("host".to_owned()),
                security_opt: Some(vec!["apparmor=unconfined".to_owned()]),
                cap_drop: Some(vec!["ALL".to_owned()]),
                cap_add: Some(vec!["KILL".to_owned()]),
                ..HostConfig::default()
            };
            let command = ["kill", "-s", signal, &format!("-{leader}")].map(str::to_owned).into();
            let sent = self.run_beside(namespace, &container, host, command, Limits { .. }).await;
            match timeout(GRACE, self.exit_status(id)).await {
                Ok(ended) => ended.map(Some),
                Err(_) => sent.map(|_| None),
            }
        };
        match ended_by("HUP").await? {
            Some(status) => Ok(status),
            None => ended_by("KILL").await?.ok_or_else(|| DockerError::missing(format!("exit status of command {id}"))),
        }
    }

    pub async fn wait_exit(&self, container: &str, options: Option<WaitContainerOptions>) -> Result<Exit, DockerError> {
        loop {
            let (status, error) = match pin!(self.api().wait_container(container, options.clone())).try_next().await {
                Ok(Some(ended)) => (code(ended.status_code), ended.error.and_then(|error| error.message)),
                Err(Error::DockerContainerWaitError { error, code: status }) => (code(status), Some(error)),
                Ok(None) => return Err(DockerError::missing(container)),
                Err(source) => return Err(source.into()),
            };
            match self.container(container).await? {
                Some(held) if is_active(&held) => (),
                held => {
                    let recorded = held.and_then(|held| held.state).filter(|_| status != 0).and_then(|state| Exit::from(&state).cause);
                    break Ok(Exit { status, cause: ExitCause::engine(error).or(recorded) });
                }
            }
        }
    }

    pub async fn tail_logs(&self, container: &str, lines: usize, limits: Limits) -> Result<String, DockerError> {
        let options = LogsOptions { stderr: true, stdout: true, tail: lines.to_string(), ..LogsOptions::default() };
        within(limits.within, container, printed(self.api().logs(container, Some(options)), limits.bytes)).await
    }
}

pub(super) async fn printed(output: impl Stream<Item = Result<LogOutput, Error>>, bytes: usize) -> Result<String, DockerError> {
    let each_end = NonZero::new(bytes / 2).unwrap_or(NonZero::<usize>::MIN);
    let held = output.try_fold(Capture::new(each_end), |mut held, frame| {
        held.push(frame.as_ref());
        ready(Ok(held))
    });
    Ok(String::from_utf8_lossy(&Vec::from(held.await?.finish())).trim_end().to_owned())
}

pub(super) fn code(status: i64) -> u32 { u32::try_from(status).unwrap_or(u32::MAX) }
