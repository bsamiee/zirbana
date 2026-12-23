use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use futures::future::OptionFuture;
use nonempty_collections::NEVec;
use zirbana_machine::Machine;

use crate::errors::{Field, ServiceError};
use crate::manager::{Control, InitSystem, ServiceManager};
use crate::plan::{Action, Change};
use crate::readiness::Readiness;
use crate::schedule::{ScheduleStatus, ScheduledService};
use crate::service::{File, FileKind, Scope, Service, ServiceId, ServicePath, Start, has_timer};
use crate::status::{Observation, ServiceStatus};

mod calendar;
mod systemctl;
mod unit_file;

use self::systemctl::{call, is_running, require, reset, systemctl};

// --- [VALUES] --------------------------------------------------------------------------

const TIMERS_TARGET: &str = "timers.target";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Systemd;

#[async_trait]
impl InitSystem for Systemd {
    fn default_path(&self) -> &'static str { "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin" }

    fn is_serial(&self) -> bool { true }

    fn units(&self, home: &Path, scope: Scope) -> PathBuf {
        match scope {
            Scope::User => home.join(".config/systemd/user"),
            Scope::System => PathBuf::from("/etc/systemd/system"),
        }
    }

    fn unit_path(&self, manager: &ServiceManager, ServiceId { name, scope }: &ServiceId, _: Start) -> PathBuf { manager.units(*scope).join(format!("{name}.service")) }

    fn associated_paths(&self, manager: &ServiceManager, id: &ServiceId, scheduled: bool) -> Vec<(ServicePath, PathBuf)> {
        if scheduled {
            let [timer, service, enabled] = timer_paths(manager, id);
            vec![(ServicePath::Timer, timer), (ServicePath::Unit, service), (ServicePath::TimerEnablement, enabled), (ServicePath::Environment, manager.environment_path(id))]
        } else {
            vec![(ServicePath::Enablement, enabled_link(manager, id))]
        }
    }

    fn files(&self, manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, File>, ServiceError> { unit_file::service(manager, service) }

    fn schedule_files(&self, manager: &ServiceManager, scheduled: &ScheduledService) -> Result<BTreeMap<PathBuf, File>, ServiceError> { unit_file::schedule(manager, scheduled) }

    fn command(&self, kind: FileKind, bytes: &[u8]) -> Option<BTreeSet<String>> { if kind == FileKind::Service { unit_file::command(str::from_utf8(bytes).ok()?) } else { Some(BTreeSet::new()) } }

    fn is_schedule(&self, kind: FileKind, _: &[u8]) -> bool { kind == FileKind::Timer }

    fn waits_outside(&self, readiness: &Readiness) -> bool { matches!(readiness, Readiness::Check { runner, .. } if runner.is_empty()) }

    fn refused(&self, _: &ServiceManager, service: &Service, observation: &Observation) -> Vec<(Field, String)> {
        let limit = observation.open_file_limit.filter(|_| service.id.scope == Scope::User);
        let refused = service.limits.open_files.filter(|files| limit.is_some_and(|limit| u64::from(files.get()) > limit));
        refused.map(|files| (Field::OpenFiles, files.to_string())).into_iter().collect()
    }

    fn log_command(&self, _: &ServiceManager, ServiceId { name, scope }: &ServiceId, lines: &str, follow: bool) -> Result<Vec<String>, ServiceError> {
        let user = (*scope == Scope::User).then_some("--user");
        let words = ["journalctl", "--no-pager", "--output=json", "--lines", lines].into_iter().chain(user).chain(follow.then_some("--follow")).chain(["--unit"]);
        Ok(words.map(str::to_owned).chain([format!("{name}.service")]).collect())
    }

    async fn is_running(&self, manager: &ServiceManager, scope: Scope) -> Result<bool, ServiceError> { is_running(manager, scope).await }

    async fn status(&self, manager: &ServiceManager, scope: Scope, name: &str) -> Result<ServiceStatus, ServiceError> { systemctl::status(manager, scope, name).await }

    async fn observe(&self, manager: &ServiceManager, prefix: &str, services: &[Service], files: BTreeMap<PathBuf, Vec<u8>>, _: NonZero<usize>) -> Result<Observation, NEVec<ServiceError>> {
        systemctl::observe(manager, prefix, services, files).await
    }

    async fn schedule_status(&self, manager: &ServiceManager, scope: Scope, name: &str) -> Result<Option<ScheduleStatus>, ServiceError> { systemctl::schedule(manager, scope, name).await }

    async fn apply(&self, manager: &ServiceManager, change: &Change) -> Result<(), ServiceError> {
        let id @ ServiceId { name, scope } = &change.service;
        let scope = *scope;
        match &change.action {
            Action::Unchanged | Action::Overridden(_) => Ok(()),
            Action::Start(files) | Action::Restart(files) | Action::Install(files) => {
                let timer = has_timer(files.keys());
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
                let timer = has_timer(paths);
                let running = is_running(manager, scope).await?;
                if running {
                    self.stop(manager, id, timer).await?;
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

    async fn control(&self, manager: &ServiceManager, ServiceId { name, scope }: &ServiceId, action: Control) -> Result<(), ServiceError> {
        let unit = format!("{name}.service");
        if matches!(action, Control::Start | Control::Restart) {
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

    async fn stop(&self, manager: &ServiceManager, ServiceId { name, scope }: &ServiceId, timer: bool) -> Result<(), ServiceError> {
        let units = [timer.then(|| format!("{name}.timer")), Some(format!("{name}.service"))];
        let arguments = ["stop", "--"].into_iter().chain(units.iter().filter_map(Option::as_deref)).collect::<Vec<_>>();
        if is_running(manager, *scope).await? { call(manager, *scope, &arguments, &[0, 5]).await } else { Ok(()) }
    }

    async fn resume(&self, manager: &ServiceManager, ServiceId { name, scope }: &ServiceId, paths: &BTreeSet<PathBuf>, active: bool) -> Result<(), ServiceError> {
        if !is_running(manager, *scope).await? {
            return Ok(());
        }
        call(manager, *scope, &["daemon-reload"], &[0]).await?;
        if active {
            let unit = format!("{name}.{}", if has_timer(paths) { "timer" } else { "service" });
            reset(manager, *scope, &unit, false).await?;
            call(manager, *scope, &["start", "--", &unit], &[0]).await?;
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn enabled_link(manager: &ServiceManager, ServiceId { name, scope }: &ServiceId) -> PathBuf { manager.units(*scope).join(format!("{}.wants", login_target(*scope))).join(format!("{name}.service")) }

fn timer_paths(manager: &ServiceManager, ServiceId { name, scope }: &ServiceId) -> [PathBuf; 3] {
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
