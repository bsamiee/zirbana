use core::iter;
use std::collections::BTreeSet;
use std::env;
use std::error::Report;
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};
use std::os::unix::process::ExitStatusExt as _;
use std::process::{self, Stdio};

use nonempty_collections::nev;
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
use zirbana_catalog::interface;
use zirbana_document::{Named, Queue, Receive, Request, Setting, Stream, given, variable};
use zirbana_planner::PlanError;
use zirbana_planner::plan::unheld;
use zirbana_planner::variables::{Connection, local_telemetry, outputs};
use zirbana_resolver::{Home, Resources, ShareKind, Work, resolved, spelled};
use zirbana_store::Share;
use zirbana_types::{Category, Name, Owner, Secret, Subject};

use super::emit::emitted;
use super::tend::tended;
use super::up::{Started, started};
use crate::{EngineError, Host, Operation, SYSTEM, processors, runtime};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn run(app: &Name, command: &[OsString], host: &Host) -> Result<u8, EngineError> {
    const fn admitting(work: &Work) -> Option<&BTreeSet<Owner>> {
        match &work.home {
            Home::Here { retention: _, senders } => Some(senders),
            Home::There(_) => None,
        }
    }
    fn named<'queues>(queues: &'queues BTreeSet<Work>, name: &Owner) -> Option<&'queues Work> { queues.iter().find(|work| work.name == *name) }
    async fn relayed<W>(from: &Receiver, mut to: W, exited: &CancellationToken) -> Result<io::Result<()>, EngineError>
    where W: AsyncWrite + Unpin {
        let mut buffer = Vec::with_capacity(8192);
        let mut written: io::Result<()> = Ok(());
        loop {
            let (ended, read) = tokio::select! {
                biased;
                () = exited.cancelled() => (true, rustix::io::read(from, spare_capacity(&mut buffer)).map_err(io::Error::from)),
                readiness = from.readable() => (false, readiness.and_then(|()| from.try_read_buf(&mut buffer))),
            };
            let last = match read {
                Ok(count) => count == 0 || (ended && count < buffer.capacity()),
                Err(error) if error.kind() == ErrorKind::WouldBlock => ended,
                Err(error) if Errno::from_io_error(&error) == Some(Errno::IO) => true,
                Err(source) => return Err(EngineError::Io { operation: Operation::Output, source }),
            };
            written = match written {
                Ok(()) if !buffer.is_empty() =>
                    try {
                        to.write_all(&buffer).await?;
                        to.flush().await?
                    },
                held => held,
            };
            buffer.clear();
            if last {
                break Ok(crate::unread(written));
            }
        }
    }
    let failed = |operation: Operation| move |source| EngineError::Io { operation, source };
    let [program, arguments @ ..] = command else { return Err(failed(Operation::Run)(ErrorKind::InvalidInput.into())) };
    let (written, document) = emitted()?;
    let apps = || document.apps.iter().map(|held| held.id.name.clone()).collect();
    let app = document.apps.iter().find(|held| held.id.name == *app).ok_or_else(|| EngineError::Stranger { app: app.clone(), held: apps() })?;
    let caller = env::vars_os().filter_map(|(name, _)| name.to_str().map(str::to_owned)).collect::<BTreeSet<_>>();
    let secrets = app.settings.iter().filter(|(_, setting)| matches!(setting, Setting::Secret));
    let secrets = secrets.map(|(key, _)| (Secret::Named(variable(key)), Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() })));
    unheld(secrets.collect(), &caller, &Subject::Local).map_err(EngineError::Unset)?;
    let Resources { containers, daemons: _, instances } = resolved(&document, SYSTEM).map_err(|refusals| written.refused(refusals))?;
    let own = |owner: &Owner| match owner {
        Owner::App { app: of, key: _ } => *of == app.id,
        Owner::Backend { name: _ } => false,
    };
    let reached = |kind: &ShareKind| match kind {
        ShareKind::Database { extensions: _, structure: _, queues, streams: _ } => queues.iter().filter_map(admitting).flatten().any(own),
        ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => false,
    };
    let needed = instances.into_iter().filter(|instance| instance.shares.iter().any(|share| own(&share.owner) || reached(&share.kind))).collect::<Vec<_>>();
    let databases = needed.iter().flat_map(|instance| instance.shares.iter()).filter_map(|share| match &share.kind {
        ShareKind::Database { extensions: _, structure: _, queues, streams: _ } => Some((&share.owner, queues)),
        ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => None,
    });
    let databases = databases.collect::<Vec<_>>();
    let homed = |sender: &Owner, name: &Owner| {
        let sending = databases.iter().find(|(owner, queues)| own(owner) && named(queues, name).is_some_and(|work| admitting(work).is_none()));
        let home = databases.iter().find_map(|(database, queues)| named(queues, name).and_then(admitting).map(|senders| (database, senders)));
        let (database, role) = match (sending, home) {
            (None, Some((database, senders))) if senders.contains(sender) => (*database, sender),
            (Some((database, _)), _) | (None, Some((database, _))) => (*database, *database),
            (None, None) => return None,
        };
        Some((spelled(database, Category::RelationalDatabase), spelled(role, Category::RelationalDatabase), spelled(name, Category::Queue)))
    };
    let unkept = |instance: &Name| EngineError::Unkept { instance: instance.clone() };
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
    runtime()?.block_on(async {
        let started = if needed.is_empty() {
            tended(&host.home.home, processors()?).await;
            None
        } else {
            Some(started(&document, host, &containers, &needed, processors()?).await?)
        };
        let record = started.as_ref().map(|Started { session: _, parts: _, record, replaced: _ }| record);
        let shares = iter::zip(given(app), app.needs.values()).map(|((key, category, member, variables), request)| {
            let instance = Name::try_new(zirbana_catalog::instance(interface(category).instance.0, member)).map_err(|refusal| PlanError::Refused(nev![refusal]))?;
            let kept = record.and_then(|record| record.instances.get(&instance)).ok_or_else(|| unkept(&instance))?;
            let login = |spelling: &str| match kept.shares.get(spelling) {
                Some(Share::Login { password } | Share::Migrated { password, migrator: _ }) => Some(password),
                Some(Share::Key { id: _, secret: _ }) | None => None,
            };
            let owner = Owner::App { app: app.id.clone(), key: key.clone() };
            let spelling = spelled(&owner, category);
            let queued = match request {
                Request::Queue(Queue { name: None, retention: _, database: _ }) => homed(&owner, &owner),
                Request::Queue(Queue { name: Some(name), retention: _, database: _ }) | Request::Receive(Receive { queue: Named { name, retention: _ }, database: _ }) =>
                    homed(&owner, &Owner::Backend { name: name.clone() }),
                Request::Postgres(_) | Request::Bucket(_) | Request::Cache | Request::Kv | Request::Stream(_) | Request::Identity(_) => None,
            };
            let connection = match request {
                Request::Postgres(_) => login(&spelling).map(|password| Connection::Database { spelling: &spelling, password }),
                Request::Cache | Request::Kv => login(&spelling).map(|password| Connection::Prefix { spelling: &spelling, password }),
                Request::Bucket(_) => match kept.shares.get(&spelling) {
                    Some(Share::Key { id, secret }) => Some(Connection::Bucket { spelling: &spelling, id, secret }),
                    Some(Share::Login { password: _ } | Share::Migrated { password: _, migrator: _ }) | None => None,
                },
                Request::Stream(Stream { retention }) => login(&spelling).map(|password| Connection::Stream { spelling: &spelling, app: &app.id.name, retention: *retention, password }),
                Request::Queue(_) | Request::Receive(_) => queued.as_ref().and_then(|(database, role, name)| Some(Connection::Queue { name, role, database, password: login(role)? })),
                Request::Identity(_) => None,
            };
            let outputs = connection.and_then(|connection| outputs(connection, member, &kept.ports)).ok_or_else(|| unkept(&instance))?;
            Ok::<_, EngineError>(variables.into_iter().filter_map(move |(property, name)| outputs.iter().find(|(of, _)| *of == property).map(|(_, value)| (name, value.clone()))))
        });
        let shares = shares.collect::<Result<Vec<_>, _>>()?.into_iter().flatten();
        let settings = app.settings.iter().filter_map(|(key, setting)| match setting {
            Setting::Plain(value) => Some((variable(key), SecretString::from(value.clone()))),
            Setting::Secret => None,
        });
        let observed = local_telemetry(&document.backend, app, process::id()).into_iter().map(|(name, value)| (name.to_owned(), SecretString::from(value)));
        let variables = iter::chain(shares, settings).chain(observed).collect::<Vec<_>>();
        let (stdout, stderr) = (io::stdout(), io::stderr());
        let opened = |of| terminal(of).map_err(failed(Operation::Terminal));
        let ((out, out_terminal), (err, err_terminal)) = (opened(stdout.as_fd())?, opened(stderr.as_fd())?);
        let listened = |kind| signal(kind).map_err(failed(Operation::Signal));
        let (mut interrupted, mut terminated, mut resized) = (listened(SignalKind::interrupt())?, listened(SignalKind::terminate())?, listened(SignalKind::window_change())?);
        let mut child = {
            let mut spawned = Command::new(program);
            spawned.args(arguments).envs(variables.iter().map(|(name, value)| (name, value.expose_secret()))).stdout(Stdio::from(out_terminal)).stderr(Stdio::from(err_terminal));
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
        let reported = |failure: EngineError| tracing::error!(failure = %Report::new(&failure), "`exec` keeps its command's status");
        let exited = CancellationToken::new();
        let waited = async {
            let _exited = exited.drop_guard_ref();
            loop {
                let forwarded = tokio::select! {
                    status = child.wait() => break status.map_err(failed(Operation::Run)),
                    Some(()) = interrupted.recv() => passed(Signal::INT),
                    Some(()) = terminated.recv() => passed(Signal::TERM),
                    Some(()) = resized.recv() => sized(stdout.as_fd(), out.as_fd()).and_then(|()| sized(stderr.as_fd(), err.as_fd())).map_err(io::Error::from).map_err(failed(Operation::Terminal)),
                };
                forwarded.unwrap_or_else(reported);
            }
        };
        let (out_relayed, err_relayed, waited) = tokio::join!(relayed(&out, tokio::io::stdout(), &exited), relayed(&err, tokio::io::stderr(), &exited), waited);
        let (out_written, err_written, ended) = (out_relayed?, err_relayed?, waited?);
        [out_written, err_written].into_iter().filter_map(Result::err).for_each(|source| reported(failed(Operation::Output)(source)));
        drop(started);
        let code = match (ended.code(), ended.signal()) {
            (Some(code), _) => code,
            (None, Some(signal)) => 128 + signal,
            (None, None) => i32::from(u8::from(ExitCode::Software)),
        };
        u8::try_from(code).map_err(|source| failed(Operation::Run)(io::Error::new(ErrorKind::InvalidData, source)))
    })
}
