use core::fmt;
use core::pin::{Pin, pin};
use core::time::Duration;

use backon::{BackoffBuilder, ExponentialBuilder};
use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::exec::{CreateExecResults, StartExecOptions, StartExecResults};
use bollard::models::{ExecConfig, ExecInspectResponse};
use bollard::query_parameters::WaitContainerOptions;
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

#[derive(Debug, PartialEq, Eq)]
pub struct Exit {
    pub status: i64,
    pub message: Option<String>,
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
            let config = ExecConfig { attach_stdin: Some(stdin.is_some()), ..config };
            let Attached { id, output, mut input } = self.attach_exec(container, config).await?;
            let mut write = pin!(async {
                match stdin {
                    Some(bytes) => {
                        input.write_all(bytes).await?;
                        input.shutdown().await
                    }
                    None => Ok(()),
                }
            });
            let mut reading = pin!(collect(output, container, limits.bytes));
            let (captured, written, status) = tokio::select! {
                biased;
                written = &mut write => (reading.await?, written, None),
                captured = &mut reading => {
                    let captured = captured?;
                    match stdin {
                        Some(_) => match self.api().inspect_exec(&id).await? {
                            ExecInspectResponse { running: Some(false), exit_code: Some(0), .. } => (captured, write.await, Some(0)),
                            ExecInspectResponse { running: Some(false), exit_code: Some(status), .. } => return Ok(Output { status, ..captured }),
                            ExecInspectResponse { running: Some(true), .. } => (captured, write.await, None),
                            _ => return Err(DockerError::missing(id)),
                        },
                        None => (captured, write.await, None),
                    }
                }
            };
            let status = match status {
                Some(status) => status,
                None => self.finished_exec(&id).await?,
            };
            match status {
                0 => written.map(|()| Output { status, ..captured }).map_err(DockerError::from),
                _ => Ok(Output { status, ..captured }),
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
        match pin!(self.api().wait_container(container, options)).try_next().await {
            Ok(Some(result)) => Ok(Exit { status: result.status_code, message: result.error.and_then(|error| error.message).filter(|message| !message.is_empty()) }),
            Err(Error::DockerContainerWaitError { error, code }) => Ok(Exit { status: code, message: (!error.is_empty()).then_some(error) }),
            Ok(None) => Err(DockerError::missing(container)),
            Err(source) => Err(source.into()),
        }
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
