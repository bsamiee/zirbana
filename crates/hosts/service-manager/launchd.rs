use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use itertools::Itertools;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::Entry;

use crate::errors::{Field, ServiceError};
use crate::manager::{InitSystem, ServiceManager, Supervisor};
use crate::schedule::ScheduledService;
use crate::service::{FileKind, Readiness, Service, ServiceId};
use crate::status::Observation;
use crate::supervision::{Attempts, Limits, Scope, Signal, Start, Stop};

mod calendar;
mod launchctl;
mod property_list;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Launchd;

#[async_trait]
impl InitSystem for Launchd {
    fn default_path(&self) -> &'static str { "/usr/bin:/bin:/usr/sbin:/sbin" }

    fn units(&self, home: &Path, scope: Scope) -> PathBuf {
        match scope {
            Scope::User => home.join("Library/LaunchAgents"),
            Scope::System => PathBuf::from("/Library/LaunchDaemons"),
        }
    }

    fn unit_path(&self, manager: &ServiceManager, id: &ServiceId, start: Start) -> PathBuf {
        match start {
            Start::Manual => manager.state_path(id, "plist"),
            Start::Boot | Start::Login => manager.units(id.scope).join(format!("{}.plist", id.name)),
        }
    }

    fn enablement(&self, _: &ServiceManager, _: &ServiceId, _: bool) -> Option<PathBuf> { None }

    fn owned_paths(&self, manager: &ServiceManager, id: &ServiceId, timer: bool) -> Vec<PathBuf> {
        let manual = (!timer).then(|| [self.unit_path(manager, id, Start::Manual), manager.state_path(id, "logs")]);
        core::iter::once(self.unit_path(manager, id, Start::Login)).chain(manual.into_iter().flatten()).collect()
    }

    fn files(&self, manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> { property_list::service(manager, service) }

    fn schedule_files(&self, manager: &ServiceManager, scheduled: &ScheduledService) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> { property_list::schedule(manager, scheduled) }

    fn command(&self, kind: FileKind, bytes: &[u8]) -> Option<BTreeSet<String>> { if kind == FileKind::PropertyList { property_list::command(bytes) } else { Some(BTreeSet::new()) } }

    fn is_schedule(&self, kind: FileKind, entry: &Entry) -> bool { kind == FileKind::PropertyList && matches!(entry, Entry::File(bytes) if property_list::is_scheduled(bytes)) }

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

    async fn connect<'manager>(&self, manager: &'manager ServiceManager, scope: Scope, _: Privilege) -> Result<Option<Box<dyn Supervisor + 'manager>>, ServiceError> {
        Ok(Some(Box::new(launchctl::Domain::connect(manager, scope).await?)))
    }
}
