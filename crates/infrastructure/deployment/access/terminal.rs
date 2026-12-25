use core::ops::ControlFlow;
use core::pin::pin;
use std::error::Report;

use bollard::container::LogOutput;
use bollard::models::ExecConfig;
use bollard::query_parameters::ResizeExecOptions;
use futures::{Stream, StreamExt, TryStreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use zirbana_docker::Docker;
use zirbana_docker::containers::exec::Attached;
use zirbana_terminal::console::{Console, OutputStreams};
use zirbana_terminal::process::ExitStatus;
use zirbana_terminal::raw_mode::Terminal;

use crate::DeploymentError;
use crate::host::Run;
use crate::ownership::NAMESPACE;
use crate::requests::Streams;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn print(messages: impl Stream<Item = Result<LogOutput, DeploymentError>>, Streams { stdout, stderr }: Streams<'_>) -> Result<(), DeploymentError> {
    relay(messages, &mut OutputStreams::new(stdout, stderr), false).await.map(drop)
}

async fn relay(
    messages: impl Stream<Item = Result<LogOutput, DeploymentError>>,
    output: &mut OutputStreams<impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>,
    is_terminal: bool,
) -> Result<ControlFlow<()>, DeploymentError> {
    let mut messages = pin!(messages);
    while let Some(frame) = messages.next().await {
        let written = match frame? {
            LogOutput::StdErr { message } => output.stderr(&message).await,
            LogOutput::StdOut { message } | LogOutput::Console { message } => output.stdout(&message).await,
            LogOutput::StdIn { message: _ } => continue,
        };
        match written {
            Err(error) if is_terminal => {
                tracing::error!(error = %Report::new(error), "could not write Docker exec output");
            }
            outcome => outcome?,
        }
        if !is_terminal && output.has_closed_stream() {
            return Ok(ControlFlow::Break(()));
        }
    }
    Ok(ControlFlow::Continue(()))
}

pub(super) async fn attached(
    run: &Run,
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
    let Attached { id, input, output } = run.bounded(async || Ok::<_, DeploymentError>(docker.attach_exec(container, config).await?)).await?;
    let attending = run.bounded(async || {
        let relaying = console.interact(
            input,
            async |streams| relay(output.map_err(DeploymentError::from), streams, tty).await,
            async |window| {
                let options = ResizeExecOptions { w: window.ws_col.into(), h: window.ws_row.into() };
                if let Err(error) = docker.api().resize_exec(&id, options).await {
                    tracing::debug!(error = %Report::new(error), "could not resize the Docker exec terminal");
                }
                Ok(())
            },
            DeploymentError::from,
        );
        let status = match relaying.await? {
            ControlFlow::Continue(()) => docker.exit_status(&id).await?,
            ControlFlow::Break(()) => docker.end_exec(const { &NAMESPACE }, &id).await?,
        };
        Ok::<_, DeploymentError>(ExitStatus::Exited(status))
    });
    match attending.await {
        Err(left) => {
            let ended = tokio::select! {
                ended = docker.end_exec(const { &NAMESPACE }, &id) => ended.map(drop).map_err(DeploymentError::from),
                () = run.signalled() => Ok(()),
            };
            DeploymentError::cleaned(Err(left), ended)
        }
        attended => attended,
    }
}
