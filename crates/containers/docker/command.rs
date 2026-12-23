use core::fmt;
use core::pin::{Pin, pin};
use core::time::Duration;
use std::collections::VecDeque;
use std::io;

use backon::{BackoffBuilder, ExponentialBuilder};
use bollard::container::{AttachContainerResults, LogOutput};
use bollard::errors::Error;
use bollard::exec::{CreateExecResults, StartExecOptions, StartExecResults};
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, ExecConfig, ExecInspectResponse};
use bollard::query_parameters::{AttachContainerOptions, CreateContainerOptions, LogsOptions, WaitContainerOptions};
use futures::{Stream, TryStreamExt};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::time::{sleep, timeout};

use crate::endpoint::Docker;
use crate::errors::{At, DockerError};
use crate::rollout::{discarded, warned};

// --- [EXECUTION] -----------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct ExecLimits {
    pub within: Duration = Duration::from_mins(2),
    pub bytes: usize = 16 * 1024 * 1024,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Captured {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: i64,
}

impl Captured {
    pub fn success(self, container: &str, command: String) -> Result<Vec<u8>, DockerError> {
        match self.status {
            0 => Ok(self.stdout),
            status => Err(DockerError::Exited { at: At::Container(container.to_owned()), command, status, said: String::from_utf8_lossy(&self.stderr).into_owned() }),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Exit {
    pub status: i64,
    pub message: Option<String>,
}

pub struct AttachedExec {
    pub id: String,
    pub input: Pin<Box<dyn AsyncWrite + Send>>,
    pub output: Pin<Box<dyn Stream<Item = Result<LogOutput, Error>> + Send>>,
}

impl fmt::Debug for AttachedExec {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result { output.debug_struct("AttachedExec").field("id", &self.id).finish_non_exhaustive() }
}

impl Docker {
    pub async fn output(&self, container: &str, config: ExecConfig) -> Result<Vec<u8>, DockerError> {
        let command = config.cmd.as_deref().unwrap_or_default().join(" ");
        self.capture(container, config, None, ExecLimits { .. }).await?.success(container, command)
    }

    pub async fn attach_exec(&self, container: &str, config: ExecConfig) -> Result<AttachedExec, DockerError> {
        let tty = config.tty.unwrap_or_default();
        let config = ExecConfig { attach_stdout: Some(true), attach_stderr: Some(true), ..config };
        let CreateExecResults { id } = self.create_exec(container, config).await?;
        match self.start_exec(&id, Some(StartExecOptions { tty, ..StartExecOptions::default() })).await? {
            StartExecResults::Attached { input, output } => Ok(AttachedExec { id, input, output }),
            StartExecResults::Detached => Err(DockerError::Unanswered { subject: id }),
        }
    }

    pub async fn capture(&self, container: &str, config: ExecConfig, stdin: Option<&[u8]>, limits: ExecLimits) -> Result<Captured, DockerError> {
        timeout(limits.within, async {
            let config = ExecConfig { attach_stdin: Some(stdin.is_some()), ..config };
            let AttachedExec { id, output, mut input } = self.attach_exec(container, config).await?;
            let mut write = pin!(async {
                match stdin {
                    Some(bytes) => {
                        input.write_all(bytes).await?;
                        input.shutdown().await
                    }
                    None => Ok(()),
                }
            });
            let mut reading = pin!(capture(output, container, limits.bytes));
            let (captured, written, status) = tokio::select! {
                biased;
                written = &mut write => (reading.await?, written, None),
                captured = &mut reading => {
                    let captured = captured?;
                    match stdin {
                        Some(_) => match self.inspect_exec(&id).await? {
                            ExecInspectResponse { running: Some(false), exit_code: Some(0), .. } => (captured, write.await, Some(0)),
                            ExecInspectResponse { running: Some(false), exit_code: Some(status), .. } => return Ok(Captured { status, ..captured }),
                            ExecInspectResponse { running: Some(true), .. } => (captured, write.await, None),
                            _ => return Err(DockerError::Unanswered { subject: id }),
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
                0 => written.map(|()| Captured { status, ..captured }).map_err(DockerError::from),
                _ => Ok(Captured { status, ..captured }),
            }
        })
        .await
        .map_err(|source| DockerError::TimedOut { subject: container.to_owned(), source })?
    }

    pub async fn exit_status(&self, id: &str) -> Result<i64, DockerError> {
        timeout(ExecLimits { .. }.within, self.finished_exec(id)).await.map_err(|source| DockerError::TimedOut { subject: id.to_owned(), source })?
    }

    async fn finished_exec(&self, id: &str) -> Result<i64, DockerError> {
        let mut delays = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_secs(1)).with_jitter().without_max_times().build();
        loop {
            let ExecInspectResponse { running, exit_code, .. } = self.inspect_exec(id).await?;
            match (running, exit_code) {
                (Some(true), _) if let Some(delay) = delays.next() => sleep(delay).await,
                (Some(false), Some(status)) => break Ok(status),
                _ => break Err(DockerError::Unanswered { subject: id.to_owned() }),
            }
        }
    }

    pub async fn wait_exit(&self, container: &str, options: Option<WaitContainerOptions>) -> Result<Exit, DockerError> {
        match pin!(self.wait_container(container, options)).try_next().await {
            Ok(Some(result)) => Ok(Exit { status: result.status_code, message: result.error.and_then(|error| error.message).filter(|message| !message.is_empty()) }),
            Err(Error::DockerContainerWaitError { error, code }) => Ok(Exit { status: code, message: (!error.is_empty()).then_some(error) }),
            Ok(None) => Err(DockerError::Unanswered { subject: container.to_owned() }),
            Err(source) => Err(source.into()),
        }
    }

    pub async fn tail_logs(&self, container: &str, lines: usize, bytes: usize, within: Duration) -> Result<String, DockerError> {
        let options = LogsOptions { stderr: true, stdout: true, tail: lines.to_string(), ..LogsOptions::default() };
        timeout(
            within,
            self.logs(container, Some(options)).try_fold(VecDeque::new(), |mut tail, frame| {
                let frame = frame.into_bytes();
                let kept = frame.iter().skip(frame.len().saturating_sub(bytes));
                let over = tail.len().saturating_add(kept.len()).saturating_sub(bytes);
                tail.drain(..over);
                tail.extend(kept);
                core::future::ready(Ok(tail))
            }),
        )
        .await
        .map_err(|source| DockerError::TimedOut { subject: container.to_owned(), source })?
        .map(|mut tail| String::from_utf8_lossy(tail.make_contiguous()).trim_end().to_owned())
        .map_err(DockerError::from)
    }
}

async fn capture(output: impl Stream<Item = Result<LogOutput, Error>>, container: &str, limit: usize) -> Result<Captured, DockerError> {
    output
        .map_err(DockerError::from)
        .try_fold(Captured::default(), |mut result, event| {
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

// --- [TEMPORARY_CONTAINERS] ------------------------------------------------------------

#[derive(Debug)]
#[must_use]
pub struct Temporary {
    docker: Docker,
    id: Option<String>,
}

impl Temporary {
    pub async fn create(docker: &Docker, body: ContainerCreateBody, platform: Option<String>) -> Result<Self, DockerError> {
        let docker = docker.clone();
        tokio::spawn(async move {
            let options = CreateContainerOptions { platform: platform.unwrap_or_default(), ..CreateContainerOptions::default() };
            let ContainerCreateResponse { id, warnings } = docker.create_container(Some(options), body).await?;
            warned(&id, warnings);
            Ok(Self { docker, id: Some(id) })
        })
        .await
        .map_err(io::Error::from)?
    }

    #[must_use]
    pub fn id(&self) -> &str { self.id.as_deref().unwrap_or_default() }

    pub async fn run(&self, limits: ExecLimits) -> Result<Captured, DockerError> {
        let id = self.id();
        timeout(limits.within, async {
            let options = AttachContainerOptions { stream: true, stdout: true, stderr: true, ..AttachContainerOptions::default() };
            let AttachContainerResults { output, input: _ } = self.docker.attach_container(id, Some(options)).await?;
            let mut start = pin!(async { self.docker.start_container(id, None).await.map_err(DockerError::from) });
            let mut reading = pin!(capture(output, id, limits.bytes));
            let captured = tokio::select! {
                settled = &mut start => { settled?; reading.await? }
                captured = &mut reading => { let captured = captured?; start.await?; captured }
            };
            match self.docker.wait_exit(id, None).await? {
                Exit { status, message: Some(error) } =>
                    Err(DockerError::WaitFailed { container: id.to_owned(), source: Error::DockerContainerWaitError { error, code: status } }),
                Exit { status, .. } => Ok(Captured { status, ..captured }),
            }
        })
        .await
        .map_err(|source| DockerError::TimedOut { subject: id.to_owned(), source })?
    }

    pub async fn close(mut self) -> Result<(), DockerError> {
        let Some(id) = self.id.take() else { return Ok(()) };
        let docker = self.docker.clone();
        tokio::spawn(async move { discarded(&docker, &id).await }).await.map_err(io::Error::from)?
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if let (Some(id), Ok(runtime)) = (self.id.take(), tokio::runtime::Handle::try_current()) {
            let docker = self.docker.clone();
            drop(runtime.spawn(async move {
                drop(discarded(&docker, &id).await.inspect_err(|error| tracing::warn!(container = id, %error, "could not remove a temporary container")));
            }));
        }
    }
}
