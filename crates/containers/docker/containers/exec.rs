use core::{future::ready, mem::DropGuard, ops::ControlFlow, pin::pin, time::Duration};
use std::{env, error::Report};

use bollard::exec::{CreateExecResults, StartExecOptions, StartExecResults};
use bollard::models::{ExecConfig, ExecInspectResponse, HostConfig};
use bollard::query_parameters::ResizeExecOptions;
use bollard::{container::LogOutput, errors::Error};
use futures::future::OptionFuture;
use futures::{FutureExt, Stream, StreamExt, TryStreamExt};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::runtime::Handle;
use tokio::time::timeout;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::console::{Console, OutputStreams};
use zirbana_terminal::process::{CommandOutput, ExitStatus, is_closed, line};
use zirbana_terminal::raw_mode::Terminal;

use super::{Container, Signal, attachment::Attached, exit_code};
use crate::client::{Docker, RESPONSE_LIMIT, pauses, within};
use crate::errors::DockerError;
use crate::ownership::Namespace;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub within: Duration = RESPONSE_LIMIT,
    pub bytes: usize = 16 * 1024 * 1024,
    pub complete_stderr: bool = false,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
        within(limits.within, container, capturing.boxed()).await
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
        let ended_by = async |signal: Signal| {
            let ExecInspectResponse { running: Some(true), pid: Some(leader), container_id: Some(container), .. } = self.api().inspect_exec(id).await? else {
                return self.exit_status(id).await.map(Some);
            };
            let sent = self.signal_process(namespace, &container, -leader, signal).await;
            match timeout(GRACE, self.exit_status(id)).await {
                Ok(ended) => ended.map(Some),
                Err(_) => sent.map(|()| None),
            }
        };
        match ended_by(Signal::Hup).await? {
            Some(status) => Ok(status),
            None => ended_by(Signal::Kill).await?.ok_or_else(|| DockerError::missing(format!("exit status of command {id}"))),
        }
    }

    // --- [SIGNALS]

    pub async fn signal(&self, namespace: &Namespace, container: &str, signal: Signal) -> Result<(), DockerError> {
        let running = self.container(container).await?.filter(Container::is_running);
        let process =
            running.and_then(|running| running.inspection.state?.pid).filter(|process| *process > 0).ok_or_else(|| DockerError::missing(format!("running program of container {container}")))?;
        self.signal_process(namespace, container, process, signal).await
    }

    async fn signal_process(&self, namespace: &Namespace, container: &str, process: i64, signal: Signal) -> Result<(), DockerError> {
        let host = HostConfig {
            pid_mode: Some("host".to_owned()),
            userns_mode: Some("host".to_owned()),
            security_opt: Some(vec!["apparmor=unconfined".to_owned()]),
            cap_drop: Some(vec!["ALL".to_owned()]),
            cap_add: Some(vec!["KILL".to_owned()]),
            ..HostConfig::default()
        };
        let command = ["kill", "-s", &signal.to_string(), &process.to_string()].map(str::to_owned).into();
        self.run_beside(namespace, container, host, command, Limits { .. }).await.map(drop)
    }
}

// --- [INTERACTION]

impl Docker {
    pub async fn interact(
        &self,
        namespace: &Namespace,
        container: &str,
        config: ExecConfig,
        console: Console<impl AsyncRead, impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>,
    ) -> Result<ExitStatus, DockerError> {
        let size = console.terminal().map(Terminal::size).transpose()?;
        let is_terminal = size.is_some();
        let term = size.and_then(|_| env::var("TERM").ok()).filter(|term| !term.is_empty()).map(|term| format!("TERM={term}"));
        let config = ExecConfig {
            tty: Some(is_terminal),
            attach_stdin: Some(true),
            console_size: size.map(|window| [window.ws_row, window.ws_col].map(usize::from).into()),
            env: Some(term.into_iter().chain(config.env.into_iter().flatten()).collect()),
            ..config
        };
        let (docker, owner, subject) = (self.clone(), namespace.clone(), container.to_owned());
        let starting = async move {
            let attached = docker.attach_exec(&subject, config).await?;
            let (runtime, command) = (Handle::current(), attached.id.clone());
            let unattended = DropGuard::new(docker, move |docker: Self| {
                docker.release_later(&runtime, async move |docker: Self| {
                    let ended = docker.end_exec(&owner, &command).await;
                    ended.map_or_else(|error| tracing::warn!(error = %Report::new(error), command, "a command may go on in its container"), drop);
                });
            });
            Ok::<_, DockerError>((attached, unattended))
        };
        let (Attached { id, input, output }, unattended) = self.finishing(Box::pin(starting)).await?;
        let relaying = console.interact(
            input,
            async |streams| relay(output, streams, is_terminal).await,
            async |window| {
                let resized = self.api().resize_exec(&id, ResizeExecOptions { w: window.ws_col.into(), h: window.ws_row.into() }).await;
                resized.unwrap_or_else(|error| tracing::debug!(error = %Report::new(error), "could not resize the terminal of a command"));
                Ok(())
            },
            DockerError::from,
        );
        let status = match relaying.await? {
            ControlFlow::Continue(()) => self.exit_status(&id).await?,
            ControlFlow::Break(()) => self.end_exec(namespace, &id).await?,
        };
        drop(DropGuard::dismiss(unattended));
        Ok(ExitStatus::Exited(status))
    }
}

async fn relay(
    output: impl Stream<Item = Result<LogOutput, Error>>,
    streams: &mut OutputStreams<impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>,
    is_terminal: bool,
) -> Result<ControlFlow<()>, DockerError> {
    let mut output = pin!(output);
    while let Some(frame) = output.try_next().await? {
        let written = match frame {
            LogOutput::StdErr { message } => streams.stderr.write(&message).await,
            LogOutput::StdOut { message } | LogOutput::Console { message } => streams.stdout.write(&message).await,
            LogOutput::StdIn { .. } => Ok(()),
        };
        match written {
            Err(error) if is_terminal => tracing::error!(error = %Report::new(error), "could not write to the terminal"),
            written => written?,
        }
        if !is_terminal && streams.has_closed_stream() {
            return Ok(ControlFlow::Break(()));
        }
    }
    Ok(ControlFlow::Continue(()))
}
