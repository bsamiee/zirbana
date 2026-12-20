use std::collections::BTreeMap;
use std::env;
use std::error::Report;
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::os::fd::AsFd;
use std::os::unix::process::ExitStatusExt;
use std::process::{self, Stdio};

use futures::future::OptionFuture;
use nonempty_collections::NEVec;
use rustix::process::{Pid, Signal};
use rustix::termios::Termios;
use secrecy::ExposeSecret;
use sysexits::ExitCode;
use tokio::io::AsyncWrite;
use tokio::process::Command;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;
use zirbana_document::application::app_secret_input;
use zirbana_document::definition::Document;
use zirbana_document::identity::LOCAL;
use zirbana_document::names::Name;
use crate::observation::telemetry::Instrumentation;
use zirbana_plan::connection::{Access, Bindings};
use zirbana_document::process::Stop;
use zirbana_terminal::process::{CapturedExit, Group};
use zirbana_plan::resources::Resources;
use zirbana_terminal::pty::Pty;
use zirbana_terminal::streams::Writer;
use zirbana_terminal::tty::forward_signal;

use crate::host::{Host, Run, processors};
use crate::housekeeping::tended;
use crate::plan::local_resources;
use crate::local::{Session, started};
use crate::{Cancel, DeploymentError, Operation};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn prepare(document: &Document, app: &Name, command: &[OsString], host: &Host) -> Result<(Command, Option<Session>), DeploymentError> {
    let failed = |operation: Operation| move |source| DeploymentError::Io { operation, source };
    let (program, arguments) = command.split_first().ok_or_else(|| failed(Operation::Run)(ErrorKind::InvalidInput.into()))?;
    let app = document
        .apps
        .iter()
        .find(|held| held.id.name() == app)
        .ok_or_else(|| DeploymentError::Stranger { app: app.clone(), held: NEVec::try_from_vec(document.apps.iter().map(|held| held.id.name().clone()).collect()) })?;
    let settings = crate::application::settings(app)?;
    let Resources { containers, instances, .. } = local_resources(document)?;
    crate::bindings::generate([app], host).await?;
    let bindings = Bindings::new(&instances);
    let parts = bindings.needed(app).into_iter().cloned().collect::<Vec<_>>();
    let bound = processors()?;
    let holding = if parts.is_empty() {
        tended(&host.home, bound).await;
        Ok(None)
    } else { Box::pin(started(document, host, &containers, &parts, None, bound)).await.map(Some) }?;
    let serving = holding.as_ref().map_or_else(Default::default, |held| crate::services::serving(&held.record));
    let shares = bindings.connect(document, app, &serving, Access::Loopback, &BTreeMap::new())?;
    let service = app.id.name().as_ref();
    let observed = Instrumentation {
        namespace: document.backend.as_ref(),
        environment: LOCAL,
        service,
        instance: &format!("{service}.{}", process::id()),
        revision: None,
        process: None,
        settings: document.telemetry.as_ref(),
    };
    let mut spawned = Command::new(program);
    env::vars_os().map(|(name, _)| name).filter(|name| app_secret_input(name)).for_each(|name| {
        spawned.env_remove(name);
    });
    spawned
        .args(arguments)
        .current_dir(&host.root)
        .env("PATH", &host.path)
        .envs(settings.iter().map(|(name, value)| (name.as_ref(), value)))
        .envs(shares.iter().map(|(name, value)| (name.as_ref(), value.expose_secret())))
        .envs(observed.variables(&app.source).into_iter().filter(|(name, _)| env::var_os(name).is_none()));
    Ok((spawned, holding))
}

pub async fn execute_captured(
    run: &mut Run, document: &Document, app: &Name, command: &[OsString], host: &Host,
    input: Option<&[u8]>, output: (impl AsyncWrite + Unpin, impl AsyncWrite + Unpin),
) -> Result<CapturedExit<Cancel>, DeploymentError> {
    let (mut command, mut holding) = run.bounded(async || prepare(document, app, command, host).await).await?;
    let mut lost = None;
    let done = {
        let interrupted = async {
            tokio::select! {
                Some(Err(error)) = OptionFuture::from(holding.as_mut().map(Session::wait)) => {
                    lost = Some(error);
                    Cancel::Requested
                }
                cancel = run.interrupted() => cancel,
            }
        };
        Group::capture(&mut command, input, output, Stop::within().into(), interrupted).await.map_err(|source| DeploymentError::Io { operation: Operation::Run, source })
    };
    let done = DeploymentError::cleaned(done, lost.map_or(Ok(()), Err));
    match holding {
        Some(session) => session.finish(done).await,
        None => done,
    }
}

pub async fn execute(run: &mut Run, document: &Document, app: &Name, command: &[OsString], host: &Host) -> Result<process::ExitCode, DeploymentError> {
    let failed = |operation: Operation| move |source| DeploymentError::Io { operation, source };
    let listened = |kind| signal(kind).map_err(failed(Operation::Signal));
    let (mut interrupted, mut terminated) = (listened(SignalKind::interrupt())?, listened(SignalKind::terminate())?);
    let (mut spawned, mut holding) = run.bounded(async || prepare(document, app, command, host).await).await?;
    let (output, diagnostics) = (Writer::stdout()?, Writer::stderr()?);
    let (out, out_terminal) = Pty::open(Termios::make_raw, Some(output.as_fd()))?;
    let (err, err_terminal) = Pty::open(Termios::make_raw, Some(diagnostics.as_fd()))?;
    let mut child = spawned.stdout(Stdio::from(out_terminal)).stderr(Stdio::from(err_terminal)).kill_on_drop(true).spawn().map_err(failed(Operation::Run))?;
    drop(spawned);
    let pid = child.id().and_then(|id| Pid::from_raw(id.cast_signed()));
    let reported = |failure: DeploymentError| tracing::error!(failure = %Report::new(&failure), "could not relay the command's terminal");
    let exited = CancellationToken::new();
    let disconnected = OptionFuture::from(holding.as_mut().map(Session::wait));
    let wait = async {
        let _exited = exited.drop_guard_ref();
        tokio::pin!(disconnected);
        loop {
            tokio::select! {
                biased;
                status = child.wait() => break status.map_err(failed(Operation::Run)),
                Some(Err(failure)) = &mut disconnected => {
                    child.kill().await.map_err(failed(Operation::Run)).unwrap_or_else(reported);
                    break Err(failure);
                },
                Some(()) = interrupted.recv() => forward_signal(pid, Signal::INT).map_err(DeploymentError::from).unwrap_or_else(reported),
                Some(()) = terminated.recv() => forward_signal(pid, Signal::TERM).map_err(DeploymentError::from).unwrap_or_else(reported),
            }
        }
    };
    let (outcome, diagnostics, status) = tokio::join!(out.relay(output, exited.cancelled()), err.relay(diagnostics, exited.cancelled()), wait);
    [outcome, diagnostics].into_iter().for_each(|written| written.map_err(DeploymentError::from).unwrap_or_else(reported));
    let ended = match holding {
        Some(session) => session.finish(status).await?,
        None => status?,
    };
    let code = match (ended.code(), ended.signal()) {
        (Some(code), _) => code,
        (None, Some(signal)) => 128 + signal,
        (None, None) => i32::from(u8::from(ExitCode::Software)),
    };
    u8::try_from(code).map(process::ExitCode::from).map_err(|source| failed(Operation::Run)(io::Error::new(ErrorKind::InvalidData, source)))
}
