use core::future::ready;
use core::num::NonZero;
use core::pin::{Pin, pin};
use core::time::Duration;
use std::collections::HashMap;
use std::io;

use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::exec::{CreateExecResults, StartExecOptions, StartExecResults};
use bollard::models::{ContainerState, ExecConfig, ExecInspectResponse};
use bollard::query_parameters::{EventsOptions, LogsOptions, WaitContainerOptions};
use futures::future::{self, OptionFuture};
use futures::{Stream, TryStreamExt};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use zirbana_terminal::capture::Capture;

use crate::client::{Docker, within};
use crate::containers::is_active;
use crate::errors::DockerError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub within: Duration = Duration::from_mins(2),
    pub bytes: usize = 16 * 1024 * 1024,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Output {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: i64,
}

impl Output {
    pub fn success(self, container: &str, command: String) -> Result<Vec<u8>, DockerError> {
        match self.status {
            0 => Ok(self.stdout),
            status => Err(DockerError::Exited { container: container.to_owned(), command, status, stderr: String::from_utf8_lossy_owned(self.stderr) }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exit {
    pub status: i64,
    pub cause: Option<ExitCause>,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum ExitCause {
    #[display("it ran out of memory")]
    OutOfMemory,
    #[display("{_0}")]
    Engine(String),
}

impl From<&ContainerState> for Exit {
    fn from(state: &ContainerState) -> Self {
        let error = state.error.clone().filter(|error| !error.is_empty());
        Self { status: state.exit_code.unwrap_or_default(), cause: (state.oom_killed == Some(true)).then_some(ExitCause::OutOfMemory).or(error.map(ExitCause::Engine)) }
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
        let command = config.cmd.as_deref().unwrap_or_default().join(" ");
        self.capture(container, config, None, Limits { .. }).await?.success(container, command)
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

    pub async fn capture(&self, container: &str, config: ExecConfig, stdin: Option<&[u8]>, limits: Limits) -> Result<Output, DockerError> {
        within(limits.within, container, async {
            let Attached { id, output, mut input } = self.attach_exec(container, ExecConfig { attach_stdin: Some(stdin.is_some()), ..config }).await?;
            let writing = OptionFuture::from(stdin.map(async |bytes| {
                input.write_all(bytes).await?;
                input.shutdown().await
            }));
            let (mut stdout, mut stderr) = (Vec::new(), Capture::default());
            let reading = output.map_err(DockerError::from).try_for_each(|frame| {
                match frame {
                    LogOutput::StdErr { message } => stderr.push(&message),
                    LogOutput::StdOut { message } | LogOutput::Console { message } => stdout.extend(message),
                    LogOutput::StdIn { message: _ } => (),
                }
                ready((stdout.len() <= limits.bytes).ok_or_else(|| DockerError::OutputLimit { container: container.to_owned(), limit: limits.bytes }))
            });
            let (written, read) = future::join(writing, reading).await;
            read?;
            match (self.finished_exec(&id).await?, written) {
                (0, Some(Err(failure))) if !is_unread(&failure) => Err(DockerError::from(failure)),
                (status, _) => Ok(Output { stdout, stderr: stderr.finish().into(), status }),
            }
        })
        .await
    }

    pub async fn exit_status(&self, id: &str) -> Result<i64, DockerError> { within(Limits { .. }.within, id, self.finished_exec(id)).await }

    async fn finished_exec(&self, id: &str) -> Result<i64, DockerError> {
        match self.api().inspect_exec(id).await? {
            ExecInspectResponse { running: Some(false), exit_code: Some(status), .. } => Ok(status),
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

    pub async fn wait_exit(&self, container: &str, options: Option<WaitContainerOptions>) -> Result<Exit, DockerError> {
        loop {
            let Exit { status, cause } = self.next_exit(container, options.clone()).await?;
            match self.container(container).await? {
                Some(held) if is_active(&held) => (),
                held => {
                    let recorded = held.as_ref().and_then(|held| held.state.as_ref()).filter(|_| status != 0).and_then(|state| Exit::from(state).cause);
                    break Ok(Exit { status, cause: cause.or(recorded) });
                }
            }
        }
    }

    async fn next_exit(&self, container: &str, options: Option<WaitContainerOptions>) -> Result<Exit, DockerError> {
        let (status, error) = match pin!(self.api().wait_container(container, options)).try_next().await {
            Ok(Some(result)) => (result.status_code, result.error.and_then(|error| error.message)),
            Err(Error::DockerContainerWaitError { error, code }) => (code, Some(error)),
            Ok(None) => return Err(DockerError::missing(container)),
            Err(source) => return Err(source.into()),
        };
        Ok(Exit { status, cause: error.filter(|error| !error.is_empty()).map(ExitCause::Engine) })
    }

    pub async fn tail_logs(&self, container: &str, lines: usize, limits: Limits) -> Result<String, DockerError> {
        let each_end = NonZero::new(limits.bytes / 2).unwrap_or(NonZero::<usize>::MIN);
        let options = LogsOptions { stderr: true, stdout: true, tail: lines.to_string(), ..LogsOptions::default() };
        let reading = self.api().logs(container, Some(options)).map_ok(LogOutput::into_bytes).try_fold(Capture::new(each_end), |mut printed, bytes| {
            printed.push(&bytes);
            ready(Ok(printed))
        });
        let printed = within(limits.within, container, reading).await?;
        Ok(String::from_utf8_lossy(&Vec::from(printed.finish())).trim_end().to_owned())
    }
}

fn is_unread(failure: &io::Error) -> bool { matches!(failure.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset | io::ErrorKind::NotConnected) }
