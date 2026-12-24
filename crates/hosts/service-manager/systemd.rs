use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::Entry;

use crate::errors::{Field, ServiceError};
use crate::manager::{InitSystem, ServiceManager, Supervisor, is_mask};
use crate::schedule::ScheduledService;
use crate::service::{FileKind, Readiness, Service, ServiceId};
use crate::status::Observation;
use crate::supervision::{Scope, Start};

mod bus;
mod calendar;
mod unit_file;

// --- [VALUES] --------------------------------------------------------------------------

const TIMERS_TARGET: &str = "timers.target";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Systemd;

#[async_trait]
impl InitSystem for Systemd {
    fn default_path(&self) -> &'static str { "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin" }

    fn units(&self, home: &Path, scope: Scope) -> PathBuf {
        match scope {
            Scope::User => home.join(".config/systemd/user"),
            Scope::System => PathBuf::from("/etc/systemd/system"),
        }
    }

    fn unit_path(&self, manager: &ServiceManager, ServiceId { name, scope }: &ServiceId, _: Start) -> PathBuf { manager.units(*scope).join(format!("{name}.service")) }

    fn enablement(&self, manager: &ServiceManager, ServiceId { name, scope }: &ServiceId, timer: bool) -> Option<PathBuf> {
        let (target, kind) = if timer { (TIMERS_TARGET, "timer") } else { (login_target(*scope), "service") };
        Some(manager.units(*scope).join(format!("{target}.wants")).join(format!("{name}.{kind}")))
    }

    fn owned_paths(&self, manager: &ServiceManager, id: &ServiceId, timer: bool) -> Vec<PathBuf> {
        let unit = self.unit_path(manager, id, Start::Boot);
        let schedule = timer.then(|| unit.with_extension("timer"));
        [Some(unit), schedule, Some(manager.state_path(id, "env")), self.enablement(manager, id, timer)].into_iter().flatten().collect()
    }

    fn files(&self, manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> { unit_file::service(manager, service) }

    fn schedule_files(&self, manager: &ServiceManager, scheduled: &ScheduledService) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> { unit_file::schedule(manager, scheduled) }

    fn command(&self, kind: FileKind, bytes: &[u8]) -> Option<BTreeSet<String>> { if kind == FileKind::Service { unit_file::command(str::from_utf8(bytes).ok()?) } else { Some(BTreeSet::new()) } }

    fn is_schedule(&self, kind: FileKind, entry: &Entry) -> bool {
        kind == FileKind::Timer
            && match entry {
                Entry::File(_) => true,
                Entry::Link(target) => is_mask(target),
            }
    }

    fn waits_outside(&self, readiness: &Readiness) -> bool { matches!(readiness, Readiness::Check { runner, .. } if runner.is_empty()) }

    fn refused(&self, _: &ServiceManager, service: &Service, observation: &Observation) -> Vec<(Field, String)> {
        let limit = observation.open_file_limit.filter(|_| service.id.scope == Scope::User);
        let files = service.limits.files.filter(|files| limit.is_some_and(|limit| u64::from(files.get()) > limit));
        let logs = service.logs.map(|logs| (Field::Logs, logs.max_size.to_string()));
        files.map(|files| (Field::OpenFiles, files.to_string())).into_iter().chain(logs).collect()
    }

    fn log_command(&self, _: &ServiceManager, ServiceId { name, scope }: &ServiceId, lines: &str, follow: bool) -> Result<Vec<String>, ServiceError> {
        let user = (*scope == Scope::User).then_some("--user");
        let words = ["journalctl", "--no-pager", "--output=json", "--lines", lines].into_iter().chain(user).chain(follow.then_some("--follow")).chain(["--unit"]);
        Ok(words.map(str::to_owned).chain([format!("{name}.service")]).collect())
    }

    async fn connect<'manager>(&self, manager: &'manager ServiceManager, scope: Scope, privilege: Privilege) -> Result<Option<Box<dyn Supervisor + 'manager>>, ServiceError> {
        let connected = bus::Bus::connect(&manager.machine, scope, privilege).await?;
        Ok(connected.map(|bus| Box::new(bus) as Box<dyn Supervisor>))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn login_target(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "default.target",
        Scope::System => "multi-user.target",
    }
}
