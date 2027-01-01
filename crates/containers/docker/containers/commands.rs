use core::pin::{Pin, pin};
use core::{mem::DropGuard, num::NonZero, ops::ControlFlow, time::Duration};
use std::{env, error::Report};

use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::exec::{CreateExecResults, StartExecOptions, StartExecResults};
use bollard::models::{ExecConfig, ExecInspectResponse, HostConfig};
use bollard::query_parameters::ResizeExecOptions;
use futures::{FutureExt, Stream, StreamExt, TryStreamExt, stream::BoxStream};
use tokio::io::AsyncWrite;
use tokio::time::timeout;
use tokio_util::bytes::Bytes;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::console::{Console, OutputStream};
use zirbana_terminal::process::{CommandOutput, ExitStatus, Process, line};
use zirbana_terminal::raw_mode::Terminal;

use super::{Container, Signal, exit_code};
use crate::client::{Docker, ProjectClient, RESPONSE_LIMIT, pauses, within};
use crate::errors::DockerError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Commands<'client> {
    pub client: &'client ProjectClient,
    pub container: &'client str,
    config: ExecConfig,
    input: &'client [u8],
    limit: Duration,
}

impl<'client> Commands<'client> {
    pub fn with(self, config: ExecConfig) -> Self { Self { config, ..self } }
    pub fn with_input(self, input: &'client [u8]) -> Self { Self { input, ..self } }
    pub fn within(self, limit: Duration) -> Self { Self { limit, ..self } }

    pub async fn open(self, words: impl IntoIterator<Item: AsRef<str>>) -> Result<Process<DockerError>, DockerError> { self.start(words, Capture::default()).await.map(|(_, process)| process) }

    pub async fn run(self, words: impl IntoIterator<Item: AsRef<str>>) -> Result<CommandOutput, DockerError> {
        let (container, input, limit) = (self.container, self.input, self.limit);
        within(limit, container, async { self.start(words, Capture::new(NonZero::<usize>::MAX)).await?.1.output(input).await }).await
    }

    pub async fn exec(self, words: impl IntoIterator<Item: AsRef<str>>) -> Result<Vec<u8>, DockerError> {
        let (container, input, limit) = (self.container, self.input, self.limit);
        within(limit, container, async { self.open(words).await?.success(input).await }).await
    }

    pub async fn interact(self, words: impl IntoIterator<Item: AsRef<str>>, console: Console<'_>) -> Result<ExitStatus, DockerError> {
        let (client, container, config) = (self.client, self.container.to_owned(), self.config(words));
        let size = console.terminal.as_ref().map(Terminal::size).transpose()?;
        let term = size.and_then(|_| env::var("TERM").ok()).filter(|term| !term.is_empty()).map(|term| format!("TERM={term}"));
        let config = ExecConfig {
            tty: Some(size.is_some()),
            console_size: size.map(|window| [window.ws_row, window.ws_col].map(usize::from).into()),
            env: Some(term.into_iter().chain(config.env.into_iter().flatten()).collect()),
            ..config
        };
        let ending = client.clone();
        let starting = async move {
            let attached = ending.attach_exec(&container, config).await?;
            let client = ending.clone();
            let end = async move |docker: Docker, exec: String| client.with(|_| docker).end_exec(&exec).await.map(drop);
            let unattended = ending.guard(attached.id.clone(), "a command may go on in its container", end);
            Ok::<_, DockerError>((attached, unattended))
        };
        let (Attached { id, input, output }, unattended) = client.finishing(Box::pin(starting)).await?;
        let relaying = console.interact(
            input,
            async |console| console.relay(frames(output)).await,
            async |window| {
                let resized = client.api().resize_exec(&id, ResizeExecOptions { w: window.ws_col.into(), h: window.ws_row.into() }).await;
                resized.unwrap_or_else(|error| tracing::debug!(error = %Report::new(error), "could not resize the terminal of a command"));
            },
        );
        let status = match relaying.await? {
            ControlFlow::Continue(()) => client.exit_status(&id).await?,
            ControlFlow::Break(()) => client.end_exec(&id).await?,
        };
        drop(DropGuard::dismiss(unattended));
        Ok(ExitStatus::Exited(status))
    }

    pub(super) async fn start(self, words: impl IntoIterator<Item: AsRef<str>>, mut diagnostics: Capture) -> Result<(String, Process<DockerError>), DockerError> {
        let (docker, container, config) = (self.client.docker.clone(), self.container.to_owned(), self.config(words));
        let command = line(config.cmd.iter().flatten());
        let Attached { id, input, output } = docker.attach_exec(&container, config).boxed().await?;
        let exec = id.clone();
        let receiving = async move |sink| {
            _ = Console::new(sink, &mut diagnostics).relay(frames(output)).await?;
            Ok((ExitStatus::Exited(docker.exit_status(&exec).await?), diagnostics))
        };
        Ok((id, Process::new(command, input, receiving, move |source| DockerError::Exited { container: container.clone(), source })))
    }

    fn config(self, words: impl IntoIterator<Item: AsRef<str>>) -> ExecConfig {
        ExecConfig { attach_stdin: Some(true), attach_stdout: Some(true), attach_stderr: Some(true), cmd: Some(words.into_iter().map(|word| word.as_ref().to_owned()).collect()), ..self.config }
    }
}

pub(crate) struct Attached {
    pub(crate) id: String,
    pub(crate) input: Pin<Box<dyn AsyncWrite + Send>>,
    pub(crate) output: BoxStream<'static, Result<LogOutput, Error>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ProjectClient {
    pub fn commands<'client>(&'client self, container: &'client str) -> Commands<'client> { Commands { client: self, container, config: ExecConfig::default(), input: &[], limit: RESPONSE_LIMIT } }
}

// --- [REQUESTS]

impl Docker {
    async fn attach_exec(&self, container: &str, config: ExecConfig) -> Result<Attached, DockerError> {
        let tty = config.tty.unwrap_or_default();
        let CreateExecResults { id } = self.api().create_exec(container, config).await?;
        let StartExecResults::Attached { input, output } = self.api().start_exec(&id, Some(StartExecOptions { tty, ..StartExecOptions::default() })).await? else {
            return Err(DockerError::missing(format!("streams of command {id}")));
        };
        Ok(Attached { id, input, output })
    }

    async fn exit_status(&self, exec: &str) -> Result<u32, DockerError> {
        let mut retry = pin!(pauses(Duration::from_secs(1)));
        loop {
            match self.api().inspect_exec(exec).await? {
                ExecInspectResponse { running: Some(false), exit_code: Some(status), .. } => break Ok(exit_code(status)),
                ExecInspectResponse { running: Some(true), .. } => retry.next().await.unwrap_or_default(),
                _ => break Err(DockerError::missing(format!("exit status of command {exec}"))),
            }
        }
    }
}

fn frames(output: impl Stream<Item = Result<LogOutput, Error>> + Send + 'static) -> BoxStream<'static, Result<(OutputStream, Bytes), DockerError>> {
    let frames = output.map_ok(|frame| match frame {
        LogOutput::StdErr { message } => (OutputStream::Stderr, message),
        frame => (OutputStream::Stdout, frame.into_bytes()),
    });
    frames.map_err(DockerError::from).boxed()
}

// --- [SIGNALS]

impl ProjectClient {
    pub async fn signal(&self, container: &str, signal: Signal) -> Result<(), DockerError> {
        let running = self.container(container).await?.filter(Container::is_running);
        let process =
            running.and_then(|running| running.inspection.state?.pid).filter(|process| *process > 0).ok_or_else(|| DockerError::missing(format!("running program of container {container}")))?;
        self.signal_process(container, process, signal).await
    }

    async fn end_exec(&self, exec: &str) -> Result<u32, DockerError> {
        const GRACE: Duration = Duration::from_secs(10);
        for signal in [Signal::Hup, Signal::Kill] {
            let ExecInspectResponse { running: Some(true), pid: Some(leader), container_id: Some(container), .. } = self.api().inspect_exec(exec).await? else { break };
            let sent = self.signal_process(&container, -leader, signal).await;
            if let Ok(ended) = timeout(GRACE, self.exit_status(exec)).await {
                return ended;
            }
            sent?;
        }
        within(GRACE, exec, self.exit_status(exec)).await
    }

    async fn signal_process(&self, container: &str, process: i64, signal: Signal) -> Result<(), DockerError> {
        let host = HostConfig {
            pid_mode: Some("host".to_owned()),
            userns_mode: Some("host".to_owned()),
            security_opt: Some(vec!["apparmor=unconfined".to_owned()]),
            cap_drop: Some(vec!["ALL".to_owned()]),
            cap_add: Some(vec!["KILL".to_owned()]),
            ..HostConfig::default()
        };
        self.run_beside(container, host, &["kill", "-s", &signal.to_string(), &process.to_string()]).await.map(drop)
    }
}
