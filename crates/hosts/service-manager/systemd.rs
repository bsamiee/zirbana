use std::path::PathBuf;

use futures::future::OptionFuture;
use zirbana_machine::Machine;

use crate::errors::ServiceError;
use crate::manager::{Control, ServiceManager};
use crate::plan::{Action, Change};
use crate::service::{FileKind, Scope, ServiceId};

mod calendar;
pub(crate) mod manager;
pub(crate) mod unit_file;

use self::manager::{call, is_running, require, reset, systemctl};

// --- [VALUES] --------------------------------------------------------------------------

const TIMERS_TARGET: &str = "timers.target";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PATHS]

pub(crate) fn enabled_link(manager: &ServiceManager, ServiceId { name, scope }: &ServiceId) -> PathBuf {
    manager.units(*scope).join(format!("{}.wants", login_target(*scope))).join(format!("{name}.service"))
}

pub(crate) fn drop_ins(manager: &ServiceManager, ServiceId { name, scope }: &ServiceId) -> PathBuf { manager.units(*scope).join(format!("{name}.service.d")) }

pub(crate) fn timer_paths(manager: &ServiceManager, ServiceId { name, scope }: &ServiceId) -> [PathBuf; 3] {
    let units = manager.units(*scope);
    let timer = format!("{name}.timer");
    [units.join(&timer), units.join(format!("{name}.service")), units.join(format!("{TIMERS_TARGET}.wants")).join(timer)]
}

const fn login_target(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "default.target",
        Scope::System => "multi-user.target",
    }
}

// --- [CHANGES]

pub(crate) async fn apply(manager: &ServiceManager, change: &Change) -> Result<(), ServiceError> {
    let id @ ServiceId { name, scope } = &change.service;
    let scope = *scope;
    match &change.action {
        Action::Unchanged | Action::Overridden(_) => Ok(()),
        Action::Start(files) | Action::Restart(files) | Action::Install(files) => {
            let timer = files.values().any(|file| file.kind == FileKind::Timer);
            let unit = format!("{name}.{}", if timer { "timer" } else { "service" });
            let running = is_running(manager, scope).await?;
            manager.install(change, files).await?;
            let stale = (timer && !files.values().any(|file| file.kind == FileKind::Environment)).then(|| manager.environment_path(id));
            manager.machine.remove(stale, scope.into()).await?;
            if running {
                call(manager, scope, &["--no-reload", "reenable", "--", &unit], &[0]).await?;
                call(manager, scope, &["daemon-reload"], &[0]).await?;
            } else if !matches!(manager.machine, Machine::Local) {
                let instance = if scope == Scope::User { "--user" } else { "--system" };
                manager.machine.exec(["env", "SYSTEMD_OFFLINE=1", "systemctl", instance, "--no-reload", "reenable", "--", &unit], &[], scope.into()).await?;
            }
            match (running, &change.action) {
                (true, action) if timer || !matches!(action, Action::Install(_)) => {
                    let restarts = matches!(action, Action::Restart(_));
                    reset(manager, scope, &unit, restarts).await?;
                    call(manager, scope, &[if restarts { "restart" } else { "start" }, "--", &unit], &[0]).await
                }
                _ => Ok(()),
            }
        }
        Action::Remove(paths) => {
            let timer = paths.iter().any(|path| FileKind::of(path) == Some(FileKind::Timer));
            let running = is_running(manager, scope).await?;
            if running {
                stop(manager, id, timer).await?;
                if timer {
                    let unit = format!("{name}.timer");
                    manager.machine.run(systemctl(scope, &["clean", "--what=state", "--", &unit]), &[], scope.into()).await?;
                    reset(manager, scope, &unit, false).await?;
                }
                reset(manager, scope, &format!("{name}.service"), false).await?;
            }
            manager.machine.remove(paths.iter().cloned().chain([manager.uploads(id)]), scope.into()).await?;
            OptionFuture::from(running.then(|| call(manager, scope, &["daemon-reload"], &[0]))).await.transpose().map(drop)
        }
    }
}

pub(crate) async fn stop(manager: &ServiceManager, ServiceId { name, scope }: &ServiceId, timer: bool) -> Result<(), ServiceError> {
    let units = [timer.then(|| format!("{name}.timer")), Some(format!("{name}.service"))];
    let arguments = ["stop", "--"].into_iter().chain(units.iter().filter_map(Option::as_deref)).collect::<Vec<_>>();
    if is_running(manager, *scope).await? { call(manager, *scope, &arguments, &[0, 5]).await } else { Ok(()) }
}

pub(crate) async fn resume(manager: &ServiceManager, ServiceId { name, scope }: &ServiceId, timer: bool, active: bool) -> Result<(), ServiceError> {
    if !is_running(manager, *scope).await? {
        return Ok(());
    }
    call(manager, *scope, &["daemon-reload"], &[0]).await?;
    if active {
        let unit = format!("{name}.{}", if timer { "timer" } else { "service" });
        reset(manager, *scope, &unit, true).await?;
        call(manager, *scope, &["start", "--", &unit], &[0, 5]).await?;
    }
    Ok(())
}

pub(crate) async fn control(manager: &ServiceManager, ServiceId { name, scope }: &ServiceId, action: Control) -> Result<(), ServiceError> {
    let unit = format!("{name}.service");
    if matches!(action, Control::Start | Control::Restart) {
        OptionFuture::from((*scope == Scope::User).then(|| manager::ensure_linger(manager))).await.transpose()?;
        reset(manager, *scope, &unit, action == Control::Restart).await?;
    }
    let signal = match action {
        Control::Signal(signal) => format!("--signal=SIG{signal}"),
        _ => String::new(),
    };
    let operation: &[&str] = match action {
        Control::Start => &["start"],
        Control::Restart => &["restart"],
        Control::Stop => &["stop"],
        Control::Enable => &["enable"],
        Control::Disable => &["disable"],
        Control::Signal(_) => &["kill", "--kill-whom=main", &signal],
    };
    let arguments = operation.iter().copied().chain(["--", &unit]).collect::<Vec<_>>();
    require(manager, systemctl(*scope, &arguments), *scope).await.map(drop)
}
