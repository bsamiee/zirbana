use core::future;
use core::pin::pin;
use std::error::Report;
use std::io::{self, ErrorKind};
use std::process::ExitCode;

use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::exec::{StartExecOptions, StartExecResults};
use bollard::models::ExecConfig;
use bollard::query_parameters::ResizeExecOptions;
use futures::{Stream, StreamExt};
use tokio::io::{AsyncWrite, AsyncWriteExt, copy};
use zirbana_docker::{Docker, DockerError};
use zirbana_terminal::{Terminal, stderr, stdin, stdout};

use crate::{DeploymentError, DriverError, Run};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn output(messages: impl Stream<Item = Result<LogOutput, Error>>, attached: bool) -> Result<(), DeploymentError> {
    async fn write(stream: &mut Option<impl AsyncWrite + Unpin>, bytes: &[u8]) -> io::Result<()> {
        let Some(writer) = stream.as_mut() else { return Ok(()) };
        let written = async {
            writer.write_all(bytes).await?;
            writer.flush().await
        }
        .await;
        if written.is_err() {
            *stream = None;
        }
        written
    }
    let (mut out, mut err) = (Some(stdout()?), Some(stderr()?));
    let mut messages = pin!(messages);
    while let Some(line) = messages.next().await {
        let line = line.map_err(DriverError::from)?;
        let written = match line {
            LogOutput::StdErr { .. } => write(&mut err, line.as_ref()).await,
            LogOutput::StdOut { .. } | LogOutput::Console { .. } | LogOutput::StdIn { .. } => write(&mut out, line.as_ref()).await,
        };
        if let Err(error) = written {
            if !attached {
                return crate::host::unread(Err(error)).map_err(DeploymentError::from);
            }
            crate::host::unread(Err(error)).unwrap_or_else(|error| tracing::error!(error = %Report::new(error), "could not write Docker exec output"));
        }
    }
    Ok(())
}

pub(super) async fn attached(run: &mut Run, docker: &Docker, container: &str, command: Vec<String>) -> Result<ExitCode, DeploymentError> {
    let mut terminal = Terminal::open()?;
    let tty = terminal.is_some();
    let size = terminal.as_ref().map(Terminal::size).transpose()?;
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
    terminal.as_mut().map(Terminal::raw).transpose()?;
    let mut source = stdin()?;
    let sending = async move {
        let sent = async {
            copy(&mut source, &mut input).await?;
            input.shutdown().await
        }
        .await;
        match sent {
            Err(closed) if matches!(closed.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::NotConnected) => (),
            sent => sent?,
        }
        drop((source, input));
        future::pending::<Result<(), DeploymentError>>().await
    };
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
    run.bound(None);
    run.bounded(async || {
        tokio::select! {
                biased;
                result = output(messages, true) => result,
                result = sending => result,
                result = resizing => result,
        }
    })
    .await?;
    drop(terminal);
    run.bounded(async || {
        let status = docker.exit_status(&id).await.map_err(DriverError::from)?;
        u8::try_from(status).map(ExitCode::from).map_err(|_| DockerError::Unanswered { subject: id }.into())
    })
    .await
}
