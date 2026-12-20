use core::pin::pin;
use std::error::Report;

use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::models::ExecConfig;
use bollard::query_parameters::ResizeExecOptions;
use futures::{Stream, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use zirbana_docker::command::AttachedExec;
use zirbana_terminal::process::Termination;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::DockerError;
use zirbana_terminal::console::{Console, Outputs};
use zirbana_terminal::tty::Terminal;

use crate::{DeploymentError, DriverError};

pub(super) async fn print(
    messages: impl Stream<Item = Result<LogOutput, Error>>,
    (stdout, stderr): (impl AsyncWrite + Unpin, impl AsyncWrite + Unpin),
) -> Result<(), DeploymentError> {
    relay(messages, &mut Outputs::new(stdout, stderr), false).await
}

async fn relay(
    messages: impl Stream<Item = Result<LogOutput, Error>>,
    output: &mut Outputs<impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>,
    interactive: bool,
) -> Result<(), DeploymentError> {
    let mut messages = pin!(messages);
    while let Some(frame) = messages.next().await {
        let written = match frame.map_err(DriverError::from)? {
            LogOutput::StdErr { message } => output.stderr(&message).await,
            frame => output.stdout(frame.as_ref()).await,
        };
        match written {
            Err(error) if interactive => tracing::error!(error = %Report::new(error), "could not write Docker exec output"),
            outcome => outcome?,
        }
        if !interactive && output.any_closed() {
            break;
        }
    }
    Ok(())
}

pub(super) async fn attached(
    docker: &Docker, container: &str, execution: ExecConfig,
    console: Console<impl AsyncRead, impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>,
) -> Result<Termination, DeploymentError> {
    let tty = console.terminal().is_some();
    let size = console.terminal().map(Terminal::size).transpose()?;
    let config = ExecConfig {
        tty: Some(tty),
        attach_stdin: Some(true),
        console_size: size.map(|window| vec![usize::from(window.ws_row), usize::from(window.ws_col)]),
        ..execution
    };
    let AttachedExec { id, input, output } = docker.attach_exec(container, config).await?;
    console.interact(
        input,
        async |streams| relay(output, streams, tty).await,
        async |window| {
            let options = ResizeExecOptions { w: window.ws_col.into(), h: window.ws_row.into() };
            if let Err(error) = docker.resize_exec(&id, options).await {
                tracing::debug!(error = %Report::new(error), "could not resize the Docker exec terminal");
            }
            Ok(())
        },
        DeploymentError::from,
    ).await?;
    let status = docker.exit_status(&id).await?;
    u8::try_from(status).map(Termination::Exited).map_err(|_| DockerError::Unanswered { subject: id }.into())
}
