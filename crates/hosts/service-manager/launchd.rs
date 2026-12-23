use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use futures::future::OptionFuture;
use itertools::Itertools;
use nonempty_collections::NEVec;

use crate::errors::{Field, ServiceError};
use crate::manager::{Control, InitSystem, ServiceManager};
use crate::plan::{Action, Change};
use crate::readiness::Readiness;
use crate::schedule::{ScheduleStatus, ScheduledService};
use crate::service::{Attempts, File, FileKind, Limits, Scope, Service, ServiceId, ServicePath, Signal, Start, Stop};
use crate::status::{Observation, ProcessState, ServiceStatus};

mod calendar;
mod launchctl;
mod property_list;

use self::launchctl::{bootout, bootstrap, domain, require, resume, run, success, target};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Launchd;

#[async_trait]
impl InitSystem for Launchd {
    fn default_path(&self) -> &'static str { "/usr/bin:/bin:/usr/sbin:/sbin" }

    fn is_serial(&self) -> bool { false }

    fn units(&self, home: &Path, scope: Scope) -> PathBuf {
        match scope {
            Scope::User => home.join("Library/LaunchAgents"),
            Scope::System => PathBuf::from("/Library/LaunchDaemons"),
        }
    }

    fn unit_path(&self, manager: &ServiceManager, ServiceId { name, scope }: &ServiceId, start: Start) -> PathBuf {
        match start {
            Start::Manual => manager.folders(*scope).state.join(format!("{name}.plist")),
            Start::Boot | Start::Login => manager.units(*scope).join(format!("{name}.plist")),
        }
    }

    fn associated_paths(&self, manager: &ServiceManager, id: &ServiceId, scheduled: bool) -> Vec<(ServicePath, PathBuf)> {
        scheduled.then(|| (ServicePath::Unit, self.unit_path(manager, id, Start::Login))).into_iter().collect()
    }

    fn files(&self, manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, File>, ServiceError> { property_list::service(manager, service) }

    fn schedule_files(&self, manager: &ServiceManager, scheduled: &ScheduledService) -> Result<BTreeMap<PathBuf, File>, ServiceError> { property_list::schedule(manager, scheduled) }

    fn command(&self, _: FileKind, bytes: &[u8]) -> Option<BTreeSet<String>> { property_list::command(bytes) }

    fn is_schedule(&self, _: FileKind, bytes: &[u8]) -> bool { property_list::is_scheduled(bytes) }

    fn waits_outside(&self, _: &Readiness) -> bool { true }

    fn refused(&self, manager: &ServiceManager, service: &Service, _: &Observation) -> Vec<(Field, String)> {
        let Service { working_directory, limits: Limits { memory, cpus, .. }, after, attempts, readiness, stop: Stop { signal, .. }, .. } = service;
        let guarded = working_directory.as_deref().filter(|folder| ["Desktop", "Documents", "Downloads"].iter().any(|name| folder.starts_with(manager.home.join(name))));
        let stated = [
            guarded.map(|folder| (Field::WorkingDirectory, folder.display().to_string())),
            memory.map(|bytes| (Field::Memory, bytes.to_string())),
            cpus.map(|count| (Field::Cpus, count.to_string())),
            (!after.is_empty()).then(|| (Field::After, after.iter().join(", "))),
            match attempts {
                Attempts::Unlimited => None,
                Attempts::Count(count) => Some((Field::Attempts, count.to_string())),
            },
            matches!(readiness, Some(Readiness::Notify { .. })).then(|| (Field::Readiness, "notify".to_owned())),
            signal.filter(|signal| *signal != Signal::Term).map(|signal| (Field::StopSignal, format!("SIG{signal}"))),
        ];
        stated.into_iter().flatten().collect()
    }

    fn log_command(&self, manager: &ServiceManager, id: &ServiceId, lines: &str, follow: bool) -> Result<Vec<String>, ServiceError> {
        let log = manager.text(&id.name, &manager.log_path(id))?;
        Ok(["tail", "-n", lines].into_iter().chain(follow.then_some("-F")).map(str::to_owned).chain([log]).collect())
    }

    async fn is_running(&self, _: &ServiceManager, _: Scope) -> Result<bool, ServiceError> { Ok(true) }

    async fn status(&self, manager: &ServiceManager, scope: Scope, name: &str) -> Result<ServiceStatus, ServiceError> { launchctl::status(manager, scope, name).await }

    async fn observe(&self, manager: &ServiceManager, prefix: &str, _: &[Service], files: BTreeMap<PathBuf, Vec<u8>>, bound: NonZero<usize>) -> Result<Observation, NEVec<ServiceError>> {
        Ok(Observation { files, services: launchctl::services(manager, prefix, bound).await?, ..Observation::default() })
    }

    async fn schedule_status(&self, manager: &ServiceManager, scope: Scope, name: &str) -> Result<Option<ScheduleStatus>, ServiceError> {
        let last_run = self.status(manager, scope, name).await?.process;
        Ok(Some(ScheduleStatus { active: last_run != ProcessState::NotLoaded, last_run, ..ScheduleStatus::default() }))
    }

    async fn apply(&self, manager: &ServiceManager, change: &Change) -> Result<(), ServiceError> {
        let id @ ServiceId { name, scope } = &change.service;
        let scope = *scope;
        let install = async |files: &BTreeMap<PathBuf, File>| {
            let logs = &manager.folders(scope).logs;
            manager.machine.exec(["mkdir", "-p", "--"].map(OsStr::new).into_iter().chain([logs.as_os_str()]), &[], scope.into()).await?;
            manager.install(change, files).await
        };
        match &change.action {
            Action::Unchanged | Action::Overridden(_) => Ok(()),
            Action::Install(files) => install(files).await,
            Action::Remove(paths) => {
                self.stop(manager, id, false).await?;
                Ok(manager.machine.remove(paths.iter().cloned().chain([manager.uploads(id)]), scope.into()).await?)
            }
            Action::Start(files) | Action::Restart(files) => {
                let (domain, _) = domain(manager, scope).await?;
                let target = format!("{domain}/{name}");
                install(files).await?;
                let restarts = matches!(change.action, Action::Restart(_));
                OptionFuture::from(restarts.then(|| bootout(manager, scope, &target))).await.transpose()?;
                let Some((list, _)) = files.iter().find(|(_, file)| file.kind == FileKind::PropertyList) else { return Ok(()) };
                let printed = require(manager, Scope::User, &["print-disabled", &domain]).await?;
                if launchctl::disabled(&String::from_utf8_lossy(&printed.stdout), name) {
                    require(manager, scope, &["enable", &target]).await?;
                }
                let loads = restarts
                    || match launchctl::status(manager, scope, name).await?.process {
                        ProcessState::Running { .. } => false,
                        ProcessState::Exited { .. } | ProcessState::Signalled { .. } => {
                            bootout(manager, scope, &target).await?;
                            true
                        }
                        ProcessState::NotLoaded => true,
                    };
                OptionFuture::from(loads.then(|| bootstrap(manager, scope, &domain, list))).await.transpose().map(drop)
            }
        }
    }

    async fn control(&self, manager: &ServiceManager, id: &ServiceId, action: Control) -> Result<(), ServiceError> {
        let scope = id.scope;
        let target = target(manager, id).await?;
        match action {
            Control::Start | Control::Restart => {
                let arguments = core::iter::once("kickstart").chain((action == Control::Restart).then_some("-k")).chain([target.as_str()]).collect::<Vec<_>>();
                let started = run(manager, scope, &arguments).await?;
                if started.status != 113 {
                    return success(manager, &arguments, started).map(drop);
                }
                let lists = [Start::Login, Start::Manual].map(|start| self.unit_path(manager, id, start));
                let held = manager.machine.read_all(lists.iter().map(AsRef::as_ref), scope.into()).await?;
                match lists.iter().find_map(|list| held.get_key_value(list)) {
                    Some((list, bytes)) => {
                        resume(manager, scope, list).await?;
                        OptionFuture::from((!property_list::runs_at_load(bytes)).then(|| kickstart(manager, scope, &target))).await.transpose().map(drop)
                    }
                    None => success(manager, &arguments, started).map(drop),
                }
            }
            Control::Stop => bootout(manager, scope, &target).await,
            Control::Enable => require(manager, scope, &["enable", &target]).await.map(drop),
            Control::Disable => require(manager, scope, &["disable", &target]).await.map(drop),
            Control::Signal(signal) => require(manager, scope, &["kill", &format!("SIG{signal}"), &target]).await.map(drop),
        }
    }

    async fn stop(&self, manager: &ServiceManager, id: &ServiceId, _: bool) -> Result<(), ServiceError> { bootout(manager, id.scope, &target(manager, id).await?).await }

    async fn resume(&self, manager: &ServiceManager, id: &ServiceId, paths: &BTreeSet<PathBuf>, active: bool) -> Result<(), ServiceError> {
        if !active {
            return Ok(());
        }
        let lists = paths.iter().filter(|path| FileKind::of(path) == Some(FileKind::PropertyList)).map(PathBuf::as_path);
        let installed = manager.machine.read_all(lists, id.scope.into()).await?;
        let login = self.unit_path(manager, id, Start::Login);
        match installed.get_key_value(&login).or_else(|| installed.first_key_value()) {
            Some((path, installed)) => {
                let (domain, _) = domain(manager, id.scope).await?;
                let process = self.status(manager, id.scope, &id.name).await?.process;
                OptionFuture::from((process == ProcessState::NotLoaded).then(|| bootstrap(manager, id.scope, &domain, path))).await.transpose()?;
                let manual = !property_list::runs_at_load(installed) && !property_list::is_scheduled(installed);
                if manual && !matches!(process, ProcessState::Running { .. }) { kickstart(manager, id.scope, &format!("{domain}/{}", id.name)).await } else { Ok(()) }
            }
            None => Ok(()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn kickstart(manager: &ServiceManager, scope: Scope, target: &str) -> Result<(), ServiceError> { require(manager, scope, &["kickstart", target]).await.map(drop) }
