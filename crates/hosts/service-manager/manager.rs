use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use futures::stream::BoxStream;
use hyper::body::Bytes;
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::{Entry, WriteOptions};
use zirbana_machine::{Machine, MachineError};

use crate::errors::{Field, ServiceError};
use crate::launchd::Launchd;
use crate::plan::Change;
use crate::readiness::Readiness;
use crate::schedule::{ScheduleStatus, ScheduledService};
use crate::service::{File, FileKind, Scope, Service, ServiceId, ServicePath, Signal, Start};
use crate::status::{Observation, ServiceStatus};
use crate::systemd::Systemd;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub(crate) trait InitSystem: Sync {
    fn default_path(&self) -> &'static str;

    fn is_serial(&self) -> bool;

    fn units(&self, home: &Path, scope: Scope) -> PathBuf;

    fn unit_path(&self, manager: &ServiceManager, id: &ServiceId, start: Start) -> PathBuf;

    fn associated_paths(&self, manager: &ServiceManager, id: &ServiceId, scheduled: bool) -> Vec<(ServicePath, PathBuf)>;

    fn files(&self, manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, File>, ServiceError>;

    fn schedule_files(&self, manager: &ServiceManager, scheduled: &ScheduledService) -> Result<BTreeMap<PathBuf, File>, ServiceError>;

    fn command(&self, kind: FileKind, bytes: &[u8]) -> Option<BTreeSet<String>>;

    fn is_schedule(&self, kind: FileKind, bytes: &[u8]) -> bool;

    fn waits_outside(&self, readiness: &Readiness) -> bool;

    fn refused(&self, manager: &ServiceManager, service: &Service, observation: &Observation) -> Vec<(Field, String)>;

    fn log_command(&self, manager: &ServiceManager, id: &ServiceId, lines: &str, follow: bool) -> Result<Vec<String>, ServiceError>;

    async fn is_running(&self, manager: &ServiceManager, scope: Scope) -> Result<bool, ServiceError>;

    async fn status(&self, manager: &ServiceManager, scope: Scope, name: &str) -> Result<ServiceStatus, ServiceError>;

    async fn observe(&self, manager: &ServiceManager, prefix: &str, services: &[Service], files: BTreeMap<PathBuf, Vec<u8>>, bound: NonZero<usize>) -> Result<Observation, NEVec<ServiceError>>;

    async fn schedule_status(&self, manager: &ServiceManager, scope: Scope, name: &str) -> Result<Option<ScheduleStatus>, ServiceError>;

    async fn apply(&self, manager: &ServiceManager, change: &Change) -> Result<(), ServiceError>;

    async fn control(&self, manager: &ServiceManager, id: &ServiceId, action: Control) -> Result<(), ServiceError>;

    async fn stop(&self, manager: &ServiceManager, id: &ServiceId, scheduled: bool) -> Result<(), ServiceError>;

    async fn resume(&self, manager: &ServiceManager, id: &ServiceId, paths: &BTreeSet<PathBuf>, active: bool) -> Result<(), ServiceError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
pub enum Manager {
    #[display("launchd")]
    Launchd,
    #[display("systemd")]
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

    pub async fn control(&self, service: &ServiceId, action: Control) -> Result<(), ServiceError> { self.manager.native().control(self, service, action).await }

    pub async fn logs(&self, service: &ServiceId, tail: usize, follow: bool) -> Result<BoxStream<'static, Result<Bytes, MachineError>>, ServiceError> {
        Ok(self.machine.stream(self.manager.native().log_command(self, service, &tail.to_string(), follow)?, service.scope.into()).await?)
    }

    pub fn files(&self, service: &Service) -> Result<BTreeMap<PathBuf, File>, ServiceError> { self.manager.native().files(self, service) }

    pub async fn installed(&self, prefix: &str, scope: Scope) -> Result<Vec<InstalledService>, NEVec<ServiceError>> {
        let folders = [self.units(scope), self.folders(scope).state.clone()].map(async |folder| self.read_folder(scope, &folder, prefix).await);
        let read = futures::future::join_all(folders).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
        Ok(read
            .into_iter()
            .flatten()
            .filter_map(|(path, bytes)| {
                let command = self.manager.native().command(FileKind::of(&path)?, &bytes);
                Some(InstalledService { service: ServiceId::new(path.file_stem()?.to_str()?.to_owned(), scope), path, command })
            })
            .collect())
    }

    #[must_use]
    pub const fn folders(&self, scope: Scope) -> &Folders {
        match scope {
            Scope::User => &self.user,
            Scope::System => &self.system,
        }
    }

    pub(crate) fn units(&self, scope: Scope) -> PathBuf { self.manager.native().units(&self.home, scope) }

    #[must_use]
    pub fn unit_path(&self, id: &ServiceId, start: Start) -> PathBuf { self.manager.native().unit_path(self, id, start) }

    pub(crate) fn associated_paths(&self, id: &ServiceId, scheduled: bool) -> impl Iterator<Item = PathBuf> {
        self.manager.native().associated_paths(self, id, scheduled).into_iter().map(|(_, path)| path)
    }

    pub(crate) fn service_paths(&self, id: &ServiceId) -> BTreeMap<ServicePath, PathBuf> {
        let native = self.manager.native();
        let unit = self.unit_path(id, Start::Login);
        let manual = self.unit_path(id, Start::Manual);
        let manual = (manual != unit).then_some((ServicePath::ManualUnit, manual));
        let files = [(ServicePath::Unit, unit), (ServicePath::Environment, self.environment_path(id)), (ServicePath::Uploads, self.uploads(id))];
        files.into_iter().chain(manual).chain(native.associated_paths(self, id, false)).chain(native.associated_paths(self, id, true)).collect()
    }

    pub(crate) fn environment_path(&self, ServiceId { name, scope }: &ServiceId) -> PathBuf { self.folders(*scope).state.join(format!("{name}.env")) }

    pub(crate) fn uploads(&self, ServiceId { name, scope }: &ServiceId) -> PathBuf { self.folders(*scope).programs.join(name) }

    #[must_use]
    pub fn log_path(&self, ServiceId { name, scope }: &ServiceId) -> PathBuf { self.folders(*scope).logs.join(format!("{name}.log")) }

    pub(crate) fn upload(&self, service: &Service) -> Option<(PathBuf, PathBuf)> { service.upload.as_ref().map(|source| (self.uploads(&service.id).join(&service.program), source.clone())) }

    pub(crate) async fn read_folder(&self, scope: Scope, folder: &Path, prefix: &str) -> Result<BTreeMap<PathBuf, Vec<u8>>, ServiceError> {
        let entries = self.machine.read_folder(folder, prefix, scope.into()).await?;
        let kept = |(path, entry): (PathBuf, Entry)| match entry {
            Entry::File(bytes) => Some((path, bytes)),
            Entry::Link(target) => {
                let masked = target == Path::new("/dev/null") && matches!(FileKind::of(&path), Some(FileKind::Service | FileKind::Timer));
                masked.then(|| (path, Vec::new()))
            }
        };
        Ok(entries.into_iter().filter_map(kept).collect())
    }

    pub(crate) async fn write(&self, ServiceId { scope, .. }: &ServiceId, files: &BTreeMap<PathBuf, File>) -> Result<(), ServiceError> {
        for (path, File { kind, bytes }) in files {
            let options = WriteOptions { mode: kind.mode(), privilege: Privilege::from(*scope), create_new: false };
            self.machine.write(path, bytes.clone(), options).await?;
        }
        Ok(())
    }

    pub(crate) fn text(&self, name: &str, path: &Path) -> Result<String, ServiceError> {
        path.to_str().map(str::to_owned).ok_or_else(|| self.unsupported(name, Field::Text, path.display().to_string()))
    }

    pub(crate) fn unsupported(&self, name: &str, field: Field, found: String) -> ServiceError { ServiceError::Unsupported { service: name.to_owned(), field, manager: self.manager, found } }
}
