use core::pin::{Pin, pin};
use core::time::Duration;
use core::{future::ready, num::NonZero};

use bollard::container::{AttachContainerResults, LogOutput};
use bollard::errors::Error;
use bollard::exec::{CreateExecResults, StartExecOptions, StartExecResults};
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, ContainerState, ExecConfig, ExecInspectResponse, HostConfig};
use bollard::query_parameters::{AttachContainerOptions, CreateContainerOptions, LogsOptions, WaitContainerOptions};
use futures::future::OptionFuture;
use futures::{Stream, StreamExt, TryStreamExt};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::process::{CommandOutput, ExitStatus, is_closed, line};

use crate::client::{Docker, within};
use crate::containers::health::{pauses, unchecked};
use crate::projects::{Namespace, warn};
use crate::{containers::is_active, errors::DockerError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub within: Duration = Duration::from_mins(2),
    pub bytes: usize = 16 * 1024 * 1024,
    pub complete_stderr: bool = false,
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
        Self { status: state.exit_code.map_or_default(exit_code), cause: killed.or_else(|| ExitCause::engine(state.error.clone())) }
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

// --- [ATTACHMENT]

impl Docker {
    pub(super) async fn attach(&self, id: &str, streams: AttachContainerOptions) -> Result<AttachContainerResults, DockerError> {
        let options = AttachContainerOptions { stream: true, stdout: true, ..streams };
        self.api().attach_container(id, Some(options)).await.map_err(DockerError::operation("attach to container", id))
    }

    pub(crate) async fn start_attached(&self, options: CreateContainerOptions, body: ContainerCreateBody) -> Result<Attached, DockerError> {
        let host = HostConfig { auto_remove: Some(true), ..body.host_config.unwrap_or_default() };
        let body =
            ContainerCreateBody { attach_stdin: Some(true), open_stdin: Some(true), stdin_once: Some(true), stop_timeout: Some(0), healthcheck: Some(unchecked()), host_config: Some(host), ..body };
        let (docker, cleanup) = (self.clone(), self.unfenced());
        let starting = async move {
            let image = body.image.as_deref().unwrap_or_default();
            loop {
                let creating = docker.api().create_container(Some(options.clone()), body.clone());
                let ContainerCreateResponse { id, warnings } = creating.await.map_err(DockerError::operation("create a container from", image))?;
                warn(&id, warnings);
                let started = async {
                    let attached = docker.attach(&id, AttachContainerOptions { stdin: true, ..AttachContainerOptions::default() }).await?;
                    docker.launch(&id).await.map(|_| attached)
                };
                match started.await {
                    Ok(AttachContainerResults { input, output }) => break Ok(Attached { id, input, output }),
                    Err(failure) if was_removed(&id, &failure) => cleanup.remove_with(&id, true).await?,
                    Err(failure) => break DockerError::cleaned(Err(failure), cleanup.remove_with(&id, true).await),
                }
            }
        };
        self.finishing(Box::pin(starting)).await
    }
}

fn was_removed(id: &str, failure: &DockerError) -> bool {
    matches!(failure, DockerError::Operation { source: Error::DockerResponseServerError { status_code: 404 | 409, message }, .. } if message.ends_with(id) || message.contains("is marked for removal"))
}

// --- [EXECUTION]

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
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            let mut diagnostics = (!limits.complete_stderr).then(Capture::default);
            let append = |stream: &mut Vec<u8>, bytes: &[u8]| {
                (bytes.len() <= limits.bytes - stream.len()).ok_or_else(|| DockerError::OutputLimit { container: container.to_owned(), limit: limits.bytes })?;
                stream.extend_from_slice(bytes);
                Ok(())
            };
            let reading = output.map_err(DockerError::from).try_for_each(|frame| {
                ready(match (frame, &mut diagnostics) {
                    (LogOutput::StdErr { message }, Some(capture)) => {
                        capture.push(&message);
                        Ok(())
                    }
                    (LogOutput::StdErr { message }, None) => append(&mut stderr, &message),
                    (frame, _) => append(&mut stdout, frame.as_ref()),
                })
            });
            let written = {
                let mut reading = pin!(reading);
                let mut writing = pin!(writing);
                tokio::select! {
                    read = &mut reading => {
                        read?;
                        writing.await
                    }
                    written = &mut writing => {
                        reading.await?;
                        written
                    }
                }
            };
            let stderr = diagnostics.map_or(stderr, |capture| capture.finish().into());
            match (self.exit_status(&id).await?, written) {
                (0, Some(Err(failure))) if !is_closed(&failure) => Err(DockerError::from(failure)),
                (status, _) => Ok(CommandOutput { status: ExitStatus::Exited(status), stdout, stderr }),
            }
        };
        within(limits.within, container, Box::pin(capturing)).await
    }

    pub async fn exit_status(&self, id: &str) -> Result<u32, DockerError> {
        let mut retry = pin!(pauses(Duration::from_secs(1)));
        loop {
            match self.api().inspect_exec(id).await? {
                ExecInspectResponse { running: Some(false), exit_code: Some(status), .. } => break Ok(exit_code(status)),
                ExecInspectResponse { running: Some(true), .. } => retry.next().await.unwrap_or_default(),
                _ => break Err(DockerError::missing(format!("exit status of command {id}"))),
            }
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
}

// --- [EXIT_AND_LOGS]

impl Docker {
    pub async fn wait_exit(&self, container: &str, options: Option<WaitContainerOptions>) -> Result<Exit, DockerError> {
        loop {
            let exit = self.wait_once(container, options.clone()).await?;
            match self.container(container).await? {
                Some(held) if is_active(&held) => (),
                held => {
                    let recorded = held.and_then(|held| held.state).filter(|_| exit.status != 0).and_then(|state| Exit::from(&state).cause);
                    break Ok(Exit { cause: exit.cause.or(recorded), ..exit });
                }
            }
        }
    }

    pub(super) async fn wait_once(&self, container: &str, options: Option<WaitContainerOptions>) -> Result<Exit, DockerError> {
        let (status, error) = match pin!(self.api().wait_container(container, options)).try_next().await {
            Ok(Some(ended)) => (ended.status_code, ended.error.and_then(|error| error.message)),
            Err(Error::DockerContainerWaitError { error, code }) => (code, Some(error)),
            Ok(None) => return Err(DockerError::missing(container)),
            Err(source) => return Err(source.into()),
        };
        Ok(Exit { status: exit_code(status), cause: ExitCause::engine(error) })
    }

    pub async fn tail_logs(&self, container: &str, lines: usize, limits: Limits) -> Result<String, DockerError> {
        let options = LogsOptions { stderr: true, stdout: true, tail: lines.to_string(), ..LogsOptions::default() };
        within(limits.within, container, collect_logs(self.api().logs(container, Some(options)), limits.bytes)).await
    }
}

pub(super) async fn collect_logs(output: impl Stream<Item = Result<LogOutput, Error>>, bytes: usize) -> Result<String, DockerError> {
    let each_end = NonZero::new(bytes / 2).unwrap_or(NonZero::<usize>::MIN);
    let mut text = capture_logs(output, each_end).await?;
    text.truncate(text.trim_end().len());
    Ok(text)
}

pub(super) async fn capture_logs(output: impl Stream<Item = Result<LogOutput, Error>>, each_end: NonZero<usize>) -> Result<String, DockerError> {
    let mut held = Capture::new(each_end);
    output
        .try_for_each(|frame| {
            held.push(frame.as_ref());
            ready(Ok(()))
        })
        .await?;
    Ok(String::from_utf8_lossy_owned(held.finish().into()))
}

pub(super) fn exit_code(status: i64) -> u32 { u32::try_from(status).unwrap_or(u32::MAX) }
