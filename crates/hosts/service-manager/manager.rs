use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use futures::stream::BoxStream;
use hyper::body::Bytes;
use nonempty_collections::NEVec;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::Entry;
use zirbana_machine::{Machine, MachineError};

use crate::errors::{Field, ServiceError};
use crate::launchd::Launchd;
use crate::schedule::{ScheduleStatus, ScheduledService};
use crate::service::{FileKind, Readiness, Service, ServiceId};
use crate::status::{Observation, ServiceStatus};
use crate::supervision::{Scope, Signal, Start};
use crate::systemd::Systemd;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub(crate) trait InitSystem: Sync {
    fn default_path(&self) -> &'static str;

    fn units(&self, home: &Path, scope: Scope) -> PathBuf;

    fn unit_path(&self, manager: &ServiceManager, id: &ServiceId, start: Start) -> PathBuf;

    fn enablement(&self, manager: &ServiceManager, id: &ServiceId, timer: bool) -> Option<PathBuf>;

    fn owned_paths(&self, manager: &ServiceManager, id: &ServiceId, timer: bool) -> Vec<PathBuf>;

    fn files(&self, manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError>;

    fn schedule_files(&self, manager: &ServiceManager, scheduled: &ScheduledService) -> Result<BTreeMap<PathBuf, Entry>, ServiceError>;

    fn command(&self, kind: FileKind, bytes: &[u8]) -> Option<BTreeSet<String>>;

    fn is_schedule(&self, kind: FileKind, entry: &Entry) -> bool;

    fn waits_outside(&self, readiness: &Readiness) -> bool;

    fn refused(&self, manager: &ServiceManager, service: &Service, observation: &Observation) -> Vec<(Field, String)>;

    fn log_command(&self, manager: &ServiceManager, id: &ServiceId, lines: &str, follow: bool) -> Result<Vec<String>, ServiceError>;

    async fn connect<'manager>(&self, manager: &'manager ServiceManager, scope: Scope, privilege: Privilege) -> Result<Option<Box<dyn Supervisor + 'manager>>, ServiceError>;
}

#[async_trait]
pub(crate) trait Supervisor: Send + Sync {
    async fn services(&self, prefix: &str, installed: BTreeSet<String>) -> Result<BTreeMap<String, ServiceStatus>, ServiceError>;

    async fn status(&self, name: &str) -> Result<ServiceStatus, ServiceError>;

    async fn schedule(&self, name: &str) -> Result<ScheduleStatus, ServiceError>;

    async fn open_file_limit(&self) -> Result<Option<u64>, ServiceError>;

    async fn reload(&self) -> Result<(), ServiceError>;

    async fn start(&self, name: &str, timer: bool, restart: bool) -> Result<(), ServiceError>;

    async fn stop(&self, name: &str, timer: bool, retired: bool) -> Result<(), ServiceError>;

    async fn control(&self, name: &str, action: Control) -> Result<(), ServiceError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Manager {
    Launchd,
    Systemd,
}

impl Manager {
    pub const LOCAL: Self = cfg_select! {
        target_os = "macos" => Self::Launchd,
        _ => Self::Systemd,
    };

    #[must_use]
    pub fn default_path(self) -> &'static str { self.native().default_path() }

    pub(crate) const fn native(self) -> &'static dyn InitSystem {
        match self {
            Self::Launchd => &Launchd,
            Self::Systemd => &Systemd,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folders {
    pub working: PathBuf,
    pub state: PathBuf,
    pub programs: PathBuf,
    pub logs: PathBuf,
}

#[derive(Debug, Clone)]
pub struct ServiceManager {
    pub machine: Machine,
    pub manager: Manager,
    pub home: PathBuf,
    pub user: Folders,
    pub system: Folders,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Start,
    Restart,
    Stop,
    Enable,
    Disable,
    Signal(Signal),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledService {
    pub service: ServiceId,
    pub path: PathBuf,
    pub command: Option<BTreeSet<String>>,
}

impl ServiceManager {
    #[must_use]
    pub const fn new(machine: Machine, home: PathBuf, user: Folders, system: Folders) -> Self {
        let manager = match machine {
            Machine::Local => Manager::LOCAL,
            Machine::Ssh(_) => Manager::Systemd,
        };
        Self { machine, manager, home, user, system }
    }

    pub async fn control(&self, ServiceId { name, scope }: &ServiceId, action: Control) -> Result<(), ServiceError> {
        let supervisor = self.connect(*scope, (*scope).into()).await?;
        supervisor.ok_or_else(|| ServiceError::Offline { manager: self.manager, scope: *scope })?.control(name, action).await
    }

    pub async fn logs(&self, service: &ServiceId, tail: usize, follow: bool) -> Result<BoxStream<'static, Result<Bytes, MachineError>>, ServiceError> {
        Ok(self.machine.stream(self.manager.native().log_command(self, service, &tail.to_string(), follow)?, service.scope.into()).await?)
    }

    pub fn files(&self, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> { self.manager.native().files(self, service) }

    pub async fn installed(&self, prefix: &str, scope: Scope) -> Result<Vec<InstalledService>, NEVec<ServiceError>> {
        let read = self.read_units(scope, prefix).await?.into_iter().filter_map(|(path, entry)| {
            let command = match entry {
                Entry::File(bytes) => self.manager.native().command(FileKind::of(&path)?, &bytes),
                Entry::Link(target) if is_mask(&target) => None,
                Entry::Link(_) => return None,
            };
            Some(InstalledService { service: ServiceId::new(path.file_stem()?.to_str()?.to_owned(), scope), path, command })
        });
        Ok(read.collect())
    }

    #[must_use]
    pub const fn folders(&self, scope: Scope) -> &Folders {
        match scope {
            Scope::User => &self.user,
            Scope::System => &self.system,
        }
    }

    pub(crate) async fn connect(&self, scope: Scope, privilege: Privilege) -> Result<Option<Box<dyn Supervisor + '_>>, ServiceError> { self.manager.native().connect(self, scope, privilege).await }

    pub(crate) fn units(&self, scope: Scope) -> PathBuf { self.manager.native().units(&self.home, scope) }

    #[must_use]
    pub fn unit_path(&self, id: &ServiceId, start: Start) -> PathBuf { self.manager.native().unit_path(self, id, start) }

    pub(crate) fn owned_paths(&self, id: &ServiceId, timer: bool) -> Vec<PathBuf> { self.manager.native().owned_paths(self, id, timer) }

    pub(crate) fn state_path(&self, ServiceId { name, scope }: &ServiceId, extension: &str) -> PathBuf { self.folders(*scope).state.join(format!("{name}.{extension}")) }

    pub(crate) fn uploads(&self, ServiceId { name, scope }: &ServiceId) -> PathBuf { self.folders(*scope).programs.join(name) }

    #[must_use]
    pub fn log_path(&self, ServiceId { name, scope }: &ServiceId) -> PathBuf { self.folders(*scope).logs.join(format!("{name}.log")) }

    pub(crate) fn upload(&self, service: &Service) -> Option<(PathBuf, PathBuf)> { service.upload.as_ref().map(|source| (self.uploads(&service.id).join(&service.program), source.clone())) }

    pub(crate) async fn read_units(&self, scope: Scope, prefix: &str) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
        let example = ServiceId::new(prefix.to_owned(), scope);
        let enabled = [false, true].into_iter().filter_map(|timer| Some(self.manager.native().enablement(self, &example, timer)?.parent()?.to_owned()));
        let folders = [self.units(scope), self.folders(scope).state.clone()].into_iter().chain(enabled).collect::<BTreeSet<_>>();
        Ok(self.machine.read_folders(folders.iter().map(PathBuf::as_path), prefix, scope.into()).await?)
    }

    pub(crate) fn text(&self, name: &str, path: &Path) -> Result<String, ServiceError> {
        path.to_str().map(str::to_owned).ok_or_else(|| self.unsupported(name, Field::Text, path.display().to_string()))
    }

    pub(crate) fn unsupported(&self, name: &str, field: Field, found: String) -> ServiceError { ServiceError::Unsupported { service: name.to_owned(), field, manager: self.manager, found } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn is_mask(target: &Path) -> bool { target == Path::new("/dev/null") }
