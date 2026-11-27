use core::iter;
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};
use std::os::unix::process::ExitStatusExt as _;
use std::process::{self, Stdio};

use nonempty_collections::NEVec;
use rustix::fs::{Mode, OFlags, open};
use rustix::io::{Errno, FdFlags, fcntl_setfd};
use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{OptionalActions, isatty, tcgetattr, tcgetwinsize, tcsetattr, tcsetwinsize};
use secrecy::{ExposeSecret as _, SecretString};
use sysexits::ExitCode;
use tokio::process::Command;
use tokio::signal::unix::{SignalKind, signal};
use tokio::task;
use zirbana_catalog::interface;
use zirbana_document::{Setting, given, variable};
use zirbana_planner::docker::PartError;
use zirbana_planner::secrets::unheld;
use zirbana_planner::variables::{outputs, telemetry};
use zirbana_resolver::{Resources, resolved, spelled};
use zirbana_store::Share;
use zirbana_types::{Generated, Name, Owner, Secret, Subject};

use super::emit::emitted;
use super::up::{Started, started};
use crate::{EngineError, Host, Operation, SYSTEM, processors, runtime};

pub(crate) fn run(app: &Name, command: &[OsString], host: &Host) -> Result<u8, EngineError> {
    let failed = |operation: Operation| move |source| EngineError::Io { operation, source };
    let [program, arguments @ ..] = command else { return Err(failed(Operation::Run)(ErrorKind::InvalidInput.into())) };
    let (written, document) = emitted()?;
    let apps = || document.apps.iter().map(|held| held.id.name.clone()).collect();
    let app = document.apps.iter().find(|held| held.id.name == *app).ok_or_else(|| EngineError::Stranger { app: app.clone(), held: apps() })?;
    let caller = env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, SecretString::from(value.into_string().ok()?)))).collect::<BTreeMap<_, _>>();
    let secrets = app.settings.iter().filter(|(_, setting)| matches!(setting, Setting::Secret));
    let secrets = secrets.map(|(key, _)| (Secret::Named(variable(key)), Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() })));
    unheld(secrets.collect(), &caller, &Subject::Local).map_err(EngineError::Unset)?;
    let Resources { containers, daemons: _, instances } = resolved(&document, SYSTEM).map_err(|refusals| written.refused(refusals))?;
    let needed = instances.into_iter().filter(|instance| instance.shares.iter().any(|share| matches!(&share.owner, Owner::App { app: of, key: _ } if *of == app.id))).collect::<Vec<_>>();
    let unkept = |instance: &Name| EngineError::Unkept { instance: instance.clone() };
    let sized = |of: BorrowedFd<'_>, controller: &OwnedFd| if isatty(of) { tcsetwinsize(controller, tcgetwinsize(of)?) } else { Ok(()) };
    let terminal = |of: BorrowedFd<'_>| -> rustix::io::Result<(OwnedFd, OwnedFd)> {
        let controller = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
        fcntl_setfd(&controller, FdFlags::CLOEXEC)?;
        grantpt(&controller)?;
        unlockpt(&controller)?;
        let terminal = open(ptsname(&controller, Vec::new())?.as_c_str(), OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC, Mode::empty())?;
        let mut modes = tcgetattr(&terminal)?;
        modes.make_raw();
        tcsetattr(&terminal, OptionalActions::Now, &modes)?;
        sized(of, &controller)?;
        Ok((controller, terminal))
    };
    let relayed = async |controller: &OwnedFd, to: BorrowedFd<'_>| {
        let (controller, to) = (File::from(controller.try_clone()?), File::from(to.try_clone_to_owned()?));
        let copied = task::spawn_blocking(move || match io::copy(&mut &controller, &mut &to) {
            Err(error) if Errno::from_io_error(&error) == Some(Errno::IO) => Ok(()),
            copied => copied.map(drop),
        });
        copied.await.map_err(io::Error::other)?
    };
    runtime()?.block_on(async {
        let started = if needed.is_empty() { None } else { Some(started(&document, host, &containers, &needed, processors()?).await?) };
        let record = started.as_ref().map(|Started { session: _, parts: _, record, replaced: _ }| record);
        let shares = given(app).map(|(key, category, member, variables)| {
            let instance = Name::try_new(zirbana_catalog::instance(interface(category).instance.0, member)).map_err(|refusal| PartError::Refused(NEVec::new(refusal)))?;
            let kept = record.and_then(|record| record.instances.get(&instance)).ok_or_else(|| unkept(&instance))?;
            let spelling = spelled(&Owner::App { app: app.id.clone(), key: key.clone() }, category);
            let held = match kept.shares.get(&spelling) {
                Some(Share::Login { password } | Share::Migrated { password, migrator: _ }) => BTreeMap::from([(Generated::Password, password.clone())]),
                Some(Share::Key { id, secret }) => BTreeMap::from([(Generated::AccessKeyId, id.clone()), (Generated::SecretAccessKey, secret.clone())]),
                None => BTreeMap::new(),
            };
            let outputs = outputs(category, member, &spelling, &kept.ports, &held).ok_or_else(|| unkept(&instance))?;
            Ok::<_, EngineError>(variables.into_iter().filter_map(move |(property, name)| outputs.iter().find(|(of, _)| *of == property).map(|(_, value)| (name, value.clone()))))
        });
        let shares = shares.collect::<Result<Vec<_>, _>>()?.into_iter().flatten();
        let settings = app.settings.iter().filter_map(|(key, setting)| match setting {
            Setting::Plain(value) => Some((variable(key), SecretString::from(value.clone()))),
            Setting::Secret => None,
        });
        let observed = telemetry(&document.backend, app, &format!("{}.{}", app.id.name, process::id())).into_iter().map(|(name, value)| (name.to_owned(), SecretString::from(value)));
        let variables = iter::chain(shares, settings).chain(observed).collect::<Vec<_>>();
        let (stdout, stderr) = (io::stdout(), io::stderr());
        let opened = |of| terminal(of).map_err(io::Error::from).map_err(failed(Operation::Terminal));
        let ((out, out_terminal), (err, err_terminal)) = (opened(stdout.as_fd())?, opened(stderr.as_fd())?);
        let listened = |kind| signal(kind).map_err(failed(Operation::Signal));
        let (mut interrupted, mut terminated, mut resized) = (listened(SignalKind::interrupt())?, listened(SignalKind::terminate())?, listened(SignalKind::window_change())?);
        let mut child = {
            let mut spawned = Command::new(program);
            spawned.args(arguments).envs(variables.iter().map(|(name, value)| (name, value.expose_secret()))).stdout(Stdio::from(out_terminal)).stderr(Stdio::from(err_terminal));
            spawned.spawn().map_err(failed(Operation::Run))?
        };
        let waited = async {
            loop {
                tokio::select! {
                    ended = child.wait() => break ended.map_err(failed(Operation::Run)),
                    Some(()) = interrupted.recv() => {}
                    Some(()) = terminated.recv() => {
                        if let Some(pid) = child.id().and_then(|pid| Pid::from_raw(pid.cast_signed())) {
                            kill_process(pid, Signal::TERM).map_err(io::Error::from).map_err(failed(Operation::Run))?;
                        }
                    }
                    Some(()) = resized.recv() => {
                        sized(stdout.as_fd(), &out).and_then(|()| sized(stderr.as_fd(), &err)).map_err(io::Error::from).map_err(failed(Operation::Terminal))?;
                    }
                }
            }
        };
        let (copied_out, copied_err, ended) = tokio::join!(relayed(&out, stdout.as_fd()), relayed(&err, stderr.as_fd()), waited);
        let ended = ended?;
        copied_out.and(copied_err).map_err(failed(Operation::Relay))?;
        drop(started);
        let code = match (ended.code(), ended.signal()) {
            (Some(code), _) => code,
            (None, Some(signal)) => 128 + signal,
            (None, None) => i32::from(u8::from(ExitCode::Software)),
        };
        u8::try_from(code).map_err(|source| failed(Operation::Run)(io::Error::new(ErrorKind::InvalidData, source)))
    })
}
