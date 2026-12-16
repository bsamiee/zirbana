use core::iter;
use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::error::Report;
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};
use std::os::unix::process::ExitStatusExt as _;
use std::process::{self, Stdio};

use futures::{StreamExt as _, stream};
use itertools::{Either, Itertools as _};
use nonempty_collections::NEVec;
use rustix::buffer::spare_capacity;
use rustix::fs::{Mode, OFlags, open};
use rustix::io::{Errno, FdFlags, fcntl_setfd, ioctl_fionbio};
use rustix::process::{Pid, Signal, getpgid, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{OptionalActions, isatty, tcgetattr, tcgetpgrp, tcgetwinsize, tcsetattr, tcsetwinsize};
use secrecy::{ExposeSecret as _, SecretString};
use sysexits::ExitCode;
use tokio::io::{AsyncWrite, AsyncWriteExt as _};
use tokio::net::unix::pipe::Receiver;
use tokio::process::Command;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;
use zirbana_document::{App, Base, Document, Kind, Name, Owner, SYSTEM, Secret, Setting, Source, Subject, VariableName, reserved};
use zirbana_plan::{Credential, Resources, Serving, connected, needed, resolved, unheld};
use zirbana_state::ShareCredentials;

use super::up::started;
use crate::host::{Host, Run, processors, unread};
use crate::housekeeping::tended;
use crate::{DeploymentError, Operation};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn exec(run: &mut Run, document: &Document, app: &Name, command: &[OsString], host: &Host) -> Result<process::ExitCode, DeploymentError> {
    async fn relayed<W>(from: &Receiver, to: W, exited: &CancellationToken) -> Result<io::Result<()>, DeploymentError>
    where W: AsyncWrite + Unpin {
        let initial = (Vec::with_capacity(rustix::param::page_size()), to, Ok(()));
        let chunks = stream::try_unfold(initial, async |(mut buffer, mut destination, written)| {
            let (ended, read) = tokio::select! {
                biased;
                () = exited.cancelled() => {
                    let stopped: rustix::io::Result<()> = cfg_select! {
                        target_os = "linux" => rustix::pty::ioctl_tiocgptpeer(from, OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)
                            .and_then(|terminal| rustix::termios::tcflow(terminal, rustix::termios::Action::OOff)),
                        _ => Ok(()),
                    };
                    (true, stopped.and_then(|()| rustix::io::read(from, spare_capacity(&mut buffer))).map_err(io::Error::from))
                }
                readiness = from.readable() => (false, readiness.and_then(|()| from.try_read_buf(&mut buffer))),
            };
            let last = match read {
                Ok(count) => Ok(count == 0 || (ended && cfg!(not(target_os = "linux")) && count < buffer.capacity())),
                Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(ended),
                Err(error) if Errno::from_io_error(&error) == Some(Errno::IO) => Ok(true),
                Err(source) => Err(DeploymentError::Io { operation: Operation::Output, source }),
            }?;
            let written = match written {
                Ok(()) if !buffer.is_empty() =>
                    try {
                        destination.write_all(&buffer).await?;
                        destination.flush().await?
                    },
                held => held,
            };
            buffer.clear();
            let (done, pending) = if last { (Some(unread(written)), Ok(())) } else { (None, written) };
            Ok::<_, DeploymentError>(Some((done, (buffer, destination, pending))))
        });
        pin!(chunks.filter_map(async |read| read.transpose()).fuse()).select_next_some().await
    }
    let failed = |operation: Operation| move |source| DeploymentError::Io { operation, source };
    let (program, arguments) = command.split_first().ok_or_else(|| failed(Operation::Run)(ErrorKind::InvalidInput.into()))?;
    let ended = {
        let (found, names) = (document.apps.iter().find(|held| held.id.name() == app), document.apps.iter().map(|held| held.id.name().clone()));
        let app = found.ok_or_else(|| DeploymentError::Stranger { app: app.clone(), held: NEVec::try_from_vec(names.collect()) })?;
        let (settings, secrets) = app.settings.iter().partition_map::<Vec<_>, BTreeMap<_, _>, _, _, _>(|(key, setting)| match setting {
            Setting::Plain(value) => Either::Left((VariableName::from(key), SecretString::from(value.clone()))),
            Setting::Secret => Either::Right((Secret::Named(VariableName::from(key)), Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() }))),
        });
        let caller = env::vars_os().filter_map(|(name, _)| name.to_str().map(str::to_owned)).collect::<BTreeSet<_>>();
        unheld(secrets, &caller, &Subject::Local).map_err(DeploymentError::Unset)?;
        let Resources { containers, daemons: _, instances } = resolved(document, SYSTEM).map_err(|refusals| DeploymentError::Refused { refusals, environment: None })?;
        let parts = needed(app, instances);
        let sized = |of: BorrowedFd<'_>, controller: BorrowedFd<'_>| if isatty(of) { tcsetwinsize(controller, tcgetwinsize(of)?) } else { Ok(()) };
        let terminal = |of: BorrowedFd<'_>| -> io::Result<(Receiver, OwnedFd)> {
            let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
            fcntl_setfd(&controller, FdFlags::CLOEXEC)?;
            ioctl_fionbio(&controller, true)?;
            grantpt(&controller)?;
            unlockpt(&controller)?;
            let terminal = open(ptsname(&controller, Vec::new())?.as_c_str(), OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty())?;
            let mut modes = tcgetattr(&terminal)?;
            modes.make_raw();
            tcsetattr(&terminal, OptionalActions::Now, &modes)?;
            sized(of, controller.as_fd())?;
            Ok((Receiver::from_owned_fd_unchecked(controller)?, terminal))
        };
        let bound = processors()?;
        let listened = |kind| signal(kind).map_err(failed(Operation::Signal));
        let (mut interrupted, mut terminated, mut resized) = (listened(SignalKind::interrupt())?, listened(SignalKind::terminate())?, listened(SignalKind::window_change())?);
        let holding = run
            .bounded(async || {
                if parts.is_empty() {
                    tended(&host.home, bound).await;
                    Ok(None)
                } else {
                    started(document, host, &containers, &parts, bound).await.map(Some)
                }
            })
            .await?;
        let serving = holding.iter().flat_map(|held| &held.record.instances).map(|(instance, kept)| {
            let credentials = kept.shares.iter().map(|(spelling, share)| (spelling.as_str(), share));
            let credentials = credentials.map(|(spelling, share)| {
                (
                    spelling,
                    match share {
                        ShareCredentials::Login { password } | ShareCredentials::Migrated { password, migrator: _ } => Credential::Password(password),
                        ShareCredentials::Key { id, secret } => Credential::Key { id, secret },
                    },
                )
            });
            (instance.clone(), Serving { ports: &kept.ports, credentials: credentials.collect() })
        });
        let shares = connected(app, &parts, &serving.collect::<BTreeMap<_, _>>())?;
        let observed = local_telemetry(&document.backend, app, process::id());
        let (stdout, stderr) = (io::stdout(), io::stderr());
        let opened = |of| terminal(of).map_err(failed(Operation::Terminal));
        let ((out, out_terminal), (err, err_terminal)) = (opened(stdout.as_fd())?, opened(stderr.as_fd())?);
        let mut child = {
            let mut spawned = Command::new(program);
            let variables = iter::chain(&shares, &settings).map(|(name, value)| (name.as_ref(), value.expose_secret()));
            spawned.args(arguments).envs(variables).envs(observed.iter().map(|(name, value)| (*name, value.as_str())));
            spawned.stdout(Stdio::from(out_terminal)).stderr(Stdio::from(err_terminal));
            spawned.kill_on_drop(true).spawn().map_err(failed(Operation::Run))?
        };
        let pid = child.id().and_then(|id| Pid::from_raw(id.cast_signed()));
        let passed = |sent: Signal| {
            let grouped = pid.map(|process| (process, getpgid(Some(process))));
            let foreground = open("/dev/tty", OFlags::RDONLY | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty()).and_then(tcgetpgrp);
            match (sent, grouped, foreground) {
                (_, None, _) => Ok(()),
                (Signal::INT, Some((_, Ok(group))), Ok(front)) if group == front => Ok(()),
                (_, Some((process, _)), _) => kill_process(process, sent),
            }
            .map_err(io::Error::from)
            .map_err(failed(Operation::Run))
        };
        let reported = |failure: DeploymentError| tracing::error!(failure = %Report::new(&failure), "`exec` keeps its command's status");
        let exited = CancellationToken::new();
        let waited = async {
            let _exited = exited.drop_guard_ref();
            let signals = (&mut child, &mut interrupted, &mut terminated, &mut resized);
            let events = stream::unfold(signals, async |(running, sigint, sigterm, sigwinch)| {
                let status = tokio::select! {
                    status = running.wait() => Some(status.map_err(failed(Operation::Run))),
                    Some(()) = sigint.recv() => { passed(Signal::INT).unwrap_or_else(reported); None },
                    Some(()) = sigterm.recv() => { passed(Signal::TERM).unwrap_or_else(reported); None },
                    Some(()) = sigwinch.recv() => {
                        sized(stdout.as_fd(), out.as_fd()).and_then(|()| sized(stderr.as_fd(), err.as_fd())).map_err(io::Error::from).map_err(failed(Operation::Terminal)).unwrap_or_else(reported);
                        None
                    },
                };
                Some((status, (running, sigint, sigterm, sigwinch)))
            });
            pin!(events.filter_map(async |status| status).fuse()).select_next_some().await
        };
        let (out_relayed, err_relayed, waited) = tokio::join!(relayed(&out, tokio::io::stdout(), &exited), relayed(&err, tokio::io::stderr(), &exited), waited);
        let (out_written, err_written, ended) = (out_relayed?, err_relayed?, waited?);
        [out_written, err_written].into_iter().filter_map(Result::err).for_each(|source| reported(failed(Operation::Output)(source)));
        drop(holding);
        ended
    };
    let code = match (ended.code(), ended.signal()) {
        (Some(code), _) => code,
        (None, Some(signal)) => 128 + signal,
        (None, None) => i32::from(u8::from(ExitCode::Software)),
    };
    u8::try_from(code).map(process::ExitCode::from).map_err(|source| failed(Operation::Run)(io::Error::new(ErrorKind::InvalidData, source)))
}

#[must_use]
pub fn local_telemetry(backend: &Name, app: &App, process: u32) -> Vec<(&'static str, String)> {
    let based = match &app.source {
        Source::Base(Base::Node(_)) => Some(("OTEL_NODE_RESOURCE_DETECTORS", "env,host,os,process")),
        Source::Base(Base::Python(_)) => Some(("OTEL_PYTHON_LOG_CORRELATION", "true")),
        Source::Base(Base::Dotnet(_) | Base::Rust(_)) | Source::Files(_) | Source::Image(_) => None,
    };
    let local = const { reserved(Kind::Environment).unwrap() };
    let attributes = format!("service.namespace={backend},deployment.environment.name={local},service.instance.id={}.{process}", app.id.name());
    let fixed = iter::chain([("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf"), ("OTEL_LOGS_EXPORTER", "none")], based).map(|(name, value)| (name, value.to_owned()));
    fixed.chain([("OTEL_SERVICE_NAME", app.id.name().to_string()), ("OTEL_RESOURCE_ATTRIBUTES", attributes)]).collect()
}
