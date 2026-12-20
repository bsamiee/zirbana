use core::future;
use core::pin::pin;
use std::error::Report;
use std::io::{self, ErrorKind};
use std::os::fd::AsFd;
use std::process::ExitCode;

use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::exec::{StartExecOptions, StartExecResults};
use bollard::models::ExecConfig;
use bollard::query_parameters::ResizeExecOptions;
use futures::{Stream, StreamExt};
use tokio::io::{AsyncWrite, AsyncWriteExt, copy};
use zirbana_docker::endpoint::Docker;
use zirbana_docker::error::DockerError;
use zirbana_terminal::streams::{reader, write_output, writer};
use zirbana_terminal::terminal::Terminal;

use crate::error::{DeploymentError, DriverError};
use crate::host::Run;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn print(messages: impl Stream<Item = Result<LogOutput, Error>>) -> Result<(), DeploymentError> {
    let out = writer(io::stdout().as_fd())?;
    let err = writer(io::stderr().as_fd())?;
    relay(messages, out, err, |error| match error.kind() {
        ErrorKind::BrokenPipe => Ok(false),
        _ => Err(error),
    })
    .await
}

async fn relay(
    messages: impl Stream<Item = Result<LogOutput, Error>>,
    output: impl AsyncWrite + Unpin,
    errors: impl AsyncWrite + Unpin,
    failed: impl Fn(io::Error) -> io::Result<bool>,
) -> Result<(), DeploymentError> {
    let (mut output, mut errors) = (Some(output), Some(errors));
    let mut messages = pin!(messages);
    while let Some(frame) = messages.next().await {
        let frame = frame.map_err(DriverError::from)?;
        let written = match frame {
            LogOutput::StdErr { .. } => write_output(&mut errors, frame.as_ref()).await,
            LogOutput::StdOut { .. } | LogOutput::Console { .. } | LogOutput::StdIn { .. } => write_output(&mut output, frame.as_ref()).await,
        };
        if let Err(error) = written
            && !failed(error)?
        {
            break;
        }
    }
    Ok(())
}

pub(super) async fn attached(run: &mut Run, docker: &Docker, container: &str, command: Vec<String>) -> Result<ExitCode, DeploymentError> {
    let (mut source, out, err) = (reader(io::stdin().as_fd())?, writer(io::stdout().as_fd())?, writer(io::stderr().as_fd())?);
    let mut terminal = Terminal::open()?;
    let tty = terminal.is_some();
    let size = terminal.as_ref().map(Terminal::size).transpose()?;
    terminal.as_mut().map(Terminal::raw).transpose()?;
    let config = ExecConfig {
        cmd: Some(command),
        tty: Some(tty),
        attach_stdin: Some(true),
        attach_stdout: Some(true),
        attach_stderr: Some(true),
        console_size: size.map(|window| vec![usize::from(window.ws_row), usize::from(window.ws_col)]),
        ..ExecConfig::default()
    };
    let (id, mut input, messages) = run
        .bounded(async || {
            let id = docker.create_exec(container, config).await.map_err(DriverError::from)?.id;
            let options = StartExecOptions { tty, ..StartExecOptions::default() };
            match docker.start_exec(&id, Some(options)).await.map_err(DriverError::from)? {
                StartExecResults::Attached { input, output } => Ok::<_, DeploymentError>((id, input, output)),
                StartExecResults::Detached => Err(DockerError::Unanswered { subject: id }.into()),
            }
        })
        .await?;
    let sending = async move {
        let sent = async {
            copy(&mut source, &mut input).await?;
            input.shutdown().await
        }
        .await;
        match sent {
            Err(error) if matches!(error.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::NotConnected) => (),
            sent => sent?,
        }
        drop((source, input));
        future::pending::<Result<(), DeploymentError>>().await
    };
    let draining = relay(messages, out, err, |error| {
        match error.kind() {
            ErrorKind::BrokenPipe => {}
            _ => tracing::error!(error = %Report::new(error), "could not write Docker exec output"),
        }
        Ok(true)
    });
    run.interruptible(async || {
        let resizing = async {
            let Some(terminal) = &mut terminal else { return future::pending().await };
            loop {
                let window = terminal.resized().await?;
                let options = ResizeExecOptions { w: window.ws_col.into(), h: window.ws_row.into() };
                if let Err(error) = docker.resize_exec(&id, options).await {
                    tracing::debug!(error = %Report::new(error), "could not resize the Docker exec terminal");
                }
            }
        };
        tokio::select! {
            biased;
            result = draining => result,
            result = sending => result,
            result = resizing => result,
        }?;
        drop(terminal);
        let status = docker.exit_status(&id).await.map_err(DriverError::from)?;
        u8::try_from(status).map(ExitCode::from).map_err(|_| DockerError::Unanswered { subject: id }.into())
    })
    .await
}
