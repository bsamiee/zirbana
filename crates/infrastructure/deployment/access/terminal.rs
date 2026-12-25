use core::pin::pin;
use std::error::Report;

use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::models::ExecConfig;
use bollard::query_parameters::ResizeExecOptions;
use futures::{Stream, TryStreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use zirbana_docker::containers::exec::Attached;
use zirbana_docker::{Docker, DockerError};
use zirbana_terminal::console::{Console, OutputStreams};
use zirbana_terminal::process::ExitStatus;
use zirbana_terminal::raw_mode::Terminal;

use crate::DeploymentError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn attributed(source: Option<&str>, line: LogOutput) -> LogOutput {
    let Some(source) = source else { return line };
    let marked = |message: &[u8]| {
        let ending: &[u8] = if message.ends_with(b"\n") { b"" } else { b"\n" };
        [source.as_bytes(), b" ", message, ending].concat().into()
    };
    match line {
        LogOutput::StdErr { message } => LogOutput::StdErr { message: marked(&message) },
        printed => LogOutput::StdOut { message: marked(&printed.into_bytes()) },
    }
}

pub(super) async fn relay<Stdout: AsyncWrite + Unpin, Stderr: AsyncWrite + Unpin>(
    messages: impl Stream<Item = Result<LogOutput, Error>>,
    output: &mut OutputStreams<Stdout, Stderr>,
    is_closed: impl Fn(&OutputStreams<Stdout, Stderr>) -> bool,
) -> Result<(), DeploymentError> {
    let mut messages = pin!(messages);
    while !is_closed(output)
        && let Some(frame) = messages.try_next().await?
    {
        match frame {
            LogOutput::StdErr { message } => output.stderr(&message).await?,
            LogOutput::StdOut { message } | LogOutput::Console { message } => output.stdout(&message).await?,
            LogOutput::StdIn { message: _ } => (),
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
    let term = tty.then(|| std::env::var("TERM").ok()).flatten().map(|term| format!("TERM={term}"));
    let env = Some(execution.env.into_iter().flatten().chain(term).collect());
    let config = ExecConfig { tty: Some(tty), attach_stdin: Some(true), console_size: size.map(|window| vec![usize::from(window.ws_row), usize::from(window.ws_col)]), env, ..execution };
    let Attached { id, input, output } = docker.attach_exec(container, config).await?;
    console
        .interact(
            input,
            async |streams| relay(output, streams, OutputStreams::all_closed).await,
            async |window| {
                let options = ResizeExecOptions { w: window.ws_col.into(), h: window.ws_row.into() };
                docker.api().resize_exec(&id, options).await.unwrap_or_else(|error| tracing::debug!(error = %Report::new(error), "could not resize the Docker exec terminal"));
                Ok(())
            },
            DeploymentError::from,
        )
        .await?;
    let status = docker.exit_status(&id).await?;
    u32::try_from(status).map(ExitStatus::Exited).map_err(|_| DockerError::Missing { subject: id }.into())
}
