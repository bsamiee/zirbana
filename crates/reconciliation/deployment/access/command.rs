use std::env;
use std::error::Report;
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::process::ExitStatusExt;
use std::process::{self, Stdio};

use futures::future::OptionFuture;
use nonempty_collections::NEVec;
use rustix::buffer::spare_capacity;
use rustix::fs::{Mode, OFlags, open};
use rustix::io::{Errno, FdFlags, fcntl_setfd, ioctl_fionbio};
use rustix::process::{Pid, Signal, getpgid, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{OptionalActions, isatty, tcgetattr, tcgetpgrp, tcgetwinsize, tcsetattr, tcsetwinsize};
use secrecy::ExposeSecret;
use sysexits::ExitCode;
use tokio::io::AsyncWrite;
use tokio::net::unix::pipe::Receiver;
use tokio::process::Command;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;
use zirbana_document::application::app_secret_input;
use zirbana_document::definition::Document;
use zirbana_document::identity::LOCAL;
use zirbana_document::names::Name;
use crate::observation::telemetry::Instrumentation;
use zirbana_plan::connection::{Access, connected, needed};
use zirbana_plan::resources::Resources;
use zirbana_terminal::streams::write_output;

use crate::host::{Host, Run, processors, ignore_broken_pipe};
use crate::housekeeping::tended;
use crate::plan::local_resources;
use crate::local::started;
use crate::error::{DeploymentError, Operation};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn execute(run: &mut Run, document: &Document, app: &Name, command: &[OsString], host: &Host) -> Result<process::ExitCode, DeploymentError> {
    let failed = |operation: Operation| move |source| DeploymentError::Io { operation, source };
    let (program, arguments) = command.split_first().ok_or_else(|| failed(Operation::Run)(ErrorKind::InvalidInput.into()))?;
    let app = document
        .apps
        .iter()
        .find(|held| held.id.name() == app)
        .ok_or_else(|| DeploymentError::Stranger { app: app.clone(), held: NEVec::try_from_vec(document.apps.iter().map(|held| held.id.name().clone()).collect()) })?;
    let settings = crate::application::settings(app)?;
    let Resources { containers, instances, .. } = local_resources(document)?;
    crate::bindings::generate([app], &host.home, &host.root)?;
    let parts = needed(app, instances);
    let bound = processors()?;
    let listened = |kind| signal(kind).map_err(failed(Operation::Signal));
    let (mut interrupted, mut terminated, mut resized) = (listened(SignalKind::interrupt())?, listened(SignalKind::terminate())?, listened(SignalKind::window_change())?);
    let mut holding = run
        .bounded(async || match parts.is_empty() {
            true => {
                tended(&host.home, bound).await;
                Ok(None)
            }
            false => Box::pin(started(document, host, &containers, &parts, None, bound)).await.map(Some),
        })
        .await?;
    let serving = holding.as_ref().map_or_else(Default::default, |held| crate::services::serving(&held.record));
    let shares = connected(document, app, &parts, &serving, Access::Loopback)?;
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
    let (stdout, stderr) = (io::stdout(), io::stderr());
    let ((out, out_terminal), (err, err_terminal)) = (terminal(stdout.as_fd()).map_err(failed(Operation::Terminal))?, terminal(stderr.as_fd()).map_err(failed(Operation::Terminal))?);
    let mut child = {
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
            .envs(observed.variables(&app.source).into_iter().filter(|(name, _)| env::var_os(name).is_none()))
            .stdout(Stdio::from(out_terminal))
            .stderr(Stdio::from(err_terminal))
            .kill_on_drop(true)
            .spawn()
            .map_err(failed(Operation::Run))?
    };
    let pid = child.id().and_then(|id| Pid::from_raw(id.cast_signed()));
    let reported = |failure: DeploymentError| tracing::error!(failure = %Report::new(&failure), "could not relay the command's terminal");
    let exited = CancellationToken::new();
    let disconnected = OptionFuture::from(holding.as_mut().map(crate::local::LocalSession::wait));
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
                Some(()) = interrupted.recv() => forward(pid, Signal::INT).map_err(failed(Operation::Run)).unwrap_or_else(reported),
                Some(()) = terminated.recv() => forward(pid, Signal::TERM).map_err(failed(Operation::Run)).unwrap_or_else(reported),
                Some(()) = resized.recv() => {
                    let sizes = resize(stdout.as_fd(), out.as_fd()).and_then(|()| resize(stderr.as_fd(), err.as_fd()));
                    sizes.map_err(io::Error::from).map_err(failed(Operation::Terminal)).unwrap_or_else(reported);
                },
            }
        }
    };
    let (outcome, diagnostics, status) = tokio::join!(relay(&out, tokio::io::stdout(), &exited), relay(&err, tokio::io::stderr(), &exited), wait);
    [outcome, diagnostics].into_iter().for_each(|written| written.map_err(failed(Operation::Output)).unwrap_or_else(reported));
    let ended = status?;
    let code = match (ended.code(), ended.signal()) {
        (Some(code), _) => code,
        (None, Some(signal)) => 128 + signal,
        (None, None) => i32::from(u8::from(ExitCode::Software)),
    };
    u8::try_from(code).map(process::ExitCode::from).map_err(|source| failed(Operation::Run)(io::Error::new(ErrorKind::InvalidData, source)))
}

// --- [TERMINALS] -----------------------------------------------------------------------

fn terminal(destination: BorrowedFd<'_>) -> io::Result<(Receiver, OwnedFd)> {
    let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
    fcntl_setfd(&controller, FdFlags::CLOEXEC)?;
    ioctl_fionbio(&controller, true)?;
    grantpt(&controller)?;
    unlockpt(&controller)?;
    let terminal = open(ptsname(&controller, Vec::new())?.as_c_str(), OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty())?;
    let mut modes = tcgetattr(&terminal)?;
    modes.make_raw();
    tcsetattr(&terminal, OptionalActions::Now, &modes)?;
    resize(destination, controller.as_fd())?;
    Ok((Receiver::from_owned_fd_unchecked(controller)?, terminal))
}

fn resize(destination: BorrowedFd<'_>, controller: BorrowedFd<'_>) -> rustix::io::Result<()> {
    isatty(destination).then(|| tcgetwinsize(destination).and_then(|size| tcsetwinsize(controller, size))).transpose().map(drop)
}

fn forward(pid: Option<Pid>, signal: Signal) -> io::Result<()> {
    pid.map(|pid| match signal {
        Signal::INT
            if getpgid(Some(pid))
                .ok()
                .zip(open("/dev/tty", OFlags::RDONLY | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty()).and_then(tcgetpgrp).ok())
                .is_some_and(|(child, front)| child == front) =>
            Ok(()),
        _ => kill_process(pid, signal),
    })
    .transpose()
    .map(drop)
    .map_err(io::Error::from)
}

async fn relay(from: &Receiver, to: impl AsyncWrite + Unpin, exited: &CancellationToken) -> io::Result<()> {
    let mut buffer = Vec::with_capacity(rustix::param::page_size());
    let mut to = Some(to);
    let mut draining = false;
    let mut written = Ok(());
    loop {
        let read = match draining {
            true => rustix::io::read(from, spare_capacity(&mut buffer)).map_err(io::Error::from),
            false => tokio::select! {
                biased;
                () = exited.cancelled() => {
                    let stopped: rustix::io::Result<()> = cfg_select! {
                        target_os = "linux" => rustix::pty::ioctl_tiocgptpeer(from, OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)
                            .and_then(|terminal| rustix::termios::tcflow(terminal, rustix::termios::Action::OOff)),
                        _ => Ok(()),
                    };
                    stopped.and_then(|()| {
                        draining = true;
                        rustix::io::read(from, spare_capacity(&mut buffer))
                    }).map_err(io::Error::from)
                },
                readiness = from.readable() => readiness.and_then(|()| from.try_read_buf(&mut buffer)),
            },
        };
        let done = match read {
            Ok(count) => count == 0 || (draining && cfg!(not(target_os = "linux")) && count < buffer.capacity()),
            Err(error) if error.kind() == ErrorKind::WouldBlock => draining,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) if Errno::from_io_error(&error) == Some(Errno::IO) => true,
            Err(error) => break Err(error),
        };
        if !buffer.is_empty() {
            written = written.and(write_output(&mut to, &buffer).await);
        }
        buffer.clear();
        if done {
            break ignore_broken_pipe(written);
        }
    }
}
