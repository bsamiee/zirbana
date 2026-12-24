use core::pin::pin;
use std::error::Report;

use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::models::ExecConfig;
use bollard::query_parameters::ResizeExecOptions;
use futures::{Stream, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use zirbana_docker::containers::exec::Attached;
use zirbana_docker::{Docker, DockerError};
use zirbana_terminal::console::{Console, OutputStreams};
use zirbana_terminal::process::ExitStatus;
use zirbana_terminal::raw_mode::Terminal;

use crate::{DeploymentError, DriverError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Mode {
    Logs,
    Exec { tty: bool },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn print(messages: impl Stream<Item = Result<LogOutput, Error>>, (stdout, stderr): (impl AsyncWrite + Unpin, impl AsyncWrite + Unpin)) -> Result<(), DeploymentError> {
    relay(messages, &mut OutputStreams::new(stdout, stderr), Mode::Logs).await
}

pub(super) fn attributed(source: Option<&str>, line: LogOutput) -> LogOutput {
    let Some(source) = source else { return line };
    let marked = |message: &[u8]| {
        let ending: &[u8] = if message.ends_with(b"\n") { b"" } else { b"\n" };
        [source.as_bytes(), b" ", message, ending].concat().into()
    };
    match line {
        LogOutput::StdErr { message } => LogOutput::StdErr { message: marked(&message) },
        LogOutput::StdOut { message } | LogOutput::Console { message } => LogOutput::StdOut { message: marked(&message) },
        input @ LogOutput::StdIn { .. } => input,
    }
}

async fn relay(messages: impl Stream<Item = Result<LogOutput, Error>>, output: &mut OutputStreams<impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>, mode: Mode) -> Result<(), DeploymentError> {
    let mut messages = pin!(messages);
    while let Some(frame) = messages.next().await {
        let written = match frame.map_err(DriverError::from)? {
            LogOutput::StdErr { message } => output.stderr(&message).await,
            LogOutput::StdOut { message } | LogOutput::Console { message } => output.stdout(&message).await,
            LogOutput::StdIn { message: _ } => continue,
        };
        match written {
            Err(error) if matches!(mode, Mode::Exec { tty: true }) => {
                tracing::error!(error = %Report::new(error), "could not write Docker exec output");
            }
            outcome => outcome?,
        }
        if match mode {
            Mode::Logs => output.any_closed(),
            Mode::Exec { tty } => !tty && output.all_closed(),
        } {
            break;
        }
    }
    Ok(())
}

pub(super) async fn attached(
    docker: &Docker,
    container: &str,
    execution: ExecConfig,
    console: Console<impl AsyncRead, impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>,
) -> Result<ExitStatus, DeploymentError> {
    let tty = console.terminal().is_some();
    let size = console.terminal().map(Terminal::size).transpose()?;
    let term = tty.then(|| std::env::var("TERM").ok()).flatten().filter(|value| !value.is_empty()).filter(|_| !execution.env.iter().flatten().any(|entry| entry.starts_with("TERM=")));
    let env = match (execution.env, term) {
        (entries, Some(value)) => Some(entries.into_iter().flatten().chain([format!("TERM={value}")]).collect()),
        (entries, None) => entries,
    };
    let config = ExecConfig { tty: Some(tty), attach_stdin: Some(true), console_size: size.map(|window| vec![usize::from(window.ws_row), usize::from(window.ws_col)]), env, ..execution };
    let Attached { id, input, output } = docker.attach_exec(container, config).await?;
    console
        .interact(
            input,
            async |streams| relay(output, streams, Mode::Exec { tty }).await,
            async |window| {
                let options = ResizeExecOptions { w: window.ws_col.into(), h: window.ws_row.into() };
                if let Err(error) = docker.api().resize_exec(&id, options).await {
                    tracing::debug!(error = %Report::new(error), "could not resize the Docker exec terminal");
                }
                Ok(())
            },
            DeploymentError::from,
        )
        .await?;
    let status = docker.exit_status(&id).await?;
    u32::try_from(status).map(ExitStatus::Exited).map_err(|_| DockerError::Missing { subject: id }.into())
}
