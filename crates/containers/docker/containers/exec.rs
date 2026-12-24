use core::fmt;
use core::pin::{Pin, pin};
use core::time::Duration;

use backon::{BackoffBuilder, ExponentialBuilder};
use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::exec::{CreateExecResults, StartExecOptions, StartExecResults};
use bollard::models::{ContainerState, ExecConfig, ExecInspectResponse};
use bollard::query_parameters::WaitContainerOptions;
use futures::future::{self, OptionFuture};
use futures::{Stream, TryStreamExt};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::time::{sleep, timeout};

use crate::client::Docker;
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

pub struct Attached {
    pub id: String,
    pub input: Pin<Box<dyn AsyncWrite + Send>>,
    pub output: Pin<Box<dyn Stream<Item = Result<LogOutput, Error>> + Send>>,
}

impl fmt::Debug for Attached {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result { output.debug_struct("Attached").field("id", &self.id).finish_non_exhaustive() }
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
        timeout(limits.within, async {
            let Attached { id, output, mut input } = self.attach_exec(container, ExecConfig { attach_stdin: Some(stdin.is_some()), ..config }).await?;
            let writing = OptionFuture::from(stdin.map(async |bytes| {
                input.write_all(bytes).await?;
                input.shutdown().await
            }));
            let (written, captured) = future::join(writing, collect(output, container, limits.bytes)).await;
            let captured = captured?;
            match self.finished_exec(&id).await? {
                0 => written.transpose().map(|_| captured).map_err(DockerError::from),
                status => Ok(Output { status, ..captured }),
            }
        })
        .await
        .map_err(|source| DockerError::TimedOut { subject: container.to_owned(), source })?
    }

    pub async fn exit_status(&self, id: &str) -> Result<i64, DockerError> {
        timeout(Limits { .. }.within, self.finished_exec(id)).await.map_err(|source| DockerError::TimedOut { subject: id.to_owned(), source })?
    }

    async fn finished_exec(&self, id: &str) -> Result<i64, DockerError> {
        let mut delays = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_secs(1)).with_jitter().without_max_times().build();
        loop {
            let ExecInspectResponse { running, exit_code, .. } = self.api().inspect_exec(id).await?;
            match (running, exit_code) {
                (Some(true), _) if let Some(delay) = delays.next() => sleep(delay).await,
                (Some(false), Some(status)) => break Ok(status),
                _ => break Err(DockerError::missing(id)),
            }
        }
    }

    pub async fn wait_exit(&self, container: &str, options: Option<WaitContainerOptions>) -> Result<Exit, DockerError> {
        let (status, error) = match pin!(self.api().wait_container(container, options)).try_next().await {
            Ok(Some(result)) => (result.status_code, result.error.and_then(|error| error.message)),
            Err(Error::DockerContainerWaitError { error, code }) => (code, Some(error)),
            Ok(None) => return Err(DockerError::missing(container)),
            Err(source) => return Err(source.into()),
        };
        let cause = match (status, error.filter(|error| !error.is_empty())) {
            (_, Some(error)) => Some(ExitCause::Engine(error)),
            (0, None) => None,
            (_, None) => self.container(container).await?.and_then(|held| Exit::from(held.state.as_ref()?).cause),
        };
        Ok(Exit { status, cause })
    }
}

pub(super) async fn collect(output: impl Stream<Item = Result<LogOutput, Error>>, container: &str, limit: usize) -> Result<Output, DockerError> {
    output
        .map_err(DockerError::from)
        .try_fold(Output::default(), |mut result, event| {
            let used = result.stdout.len().saturating_add(result.stderr.len());
            let (target, message) = match event {
                LogOutput::StdErr { message } => (&mut result.stderr, message),
                LogOutput::StdOut { message } | LogOutput::Console { message } => (&mut result.stdout, message),
                LogOutput::StdIn { message: _ } => return core::future::ready(Ok(result)),
            };
            let next =
                (message.len() <= limit.saturating_sub(used)).then(|| target.extend(message)).ok_or_else(|| DockerError::OutputLimit { container: container.to_owned(), limit }).map(|()| result);
            core::future::ready(next)
        })
        .await
}
