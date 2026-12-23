use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use validated::Validated;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::{Entry, WriteOptions};

use crate::errors::{Field, ServiceError};
use crate::service::{File, FileKind, Scope, Service, ServiceId, Signal, Start};
use crate::status::ServiceStatus;
use crate::{launchd, systemd};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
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

    pub fn decode_status(self, name: &str, exit: u32, output: &str) -> Result<ServiceStatus, ServiceError> {
        match self {
            Self::Launchd => launchd::launchctl::decode(name, exit, output),
            Self::Systemd => systemd::manager::decode(name, exit, output),
        }
    }

    pub(crate) const fn default_path(self) -> &'static str {
        match self {
            Self::Launchd => "/usr/bin:/bin:/usr/sbin:/sbin",
            Self::Systemd => "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin",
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
pub struct Installed {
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

    pub async fn control(&self, service: &ServiceId, action: Control) -> Result<(), ServiceError> {
        match self.manager {
            Manager::Launchd => launchd::control(self, service, action).await,
            Manager::Systemd => systemd::control(self, service, action).await,
        }
    }

    pub fn files(&self, service: &Service) -> Result<BTreeMap<PathBuf, File>, ServiceError> {
        match self.manager {
            Manager::Launchd => launchd::property_list::service(self, service),
            Manager::Systemd => systemd::unit_file::service(self, service),
        }
    }

    pub async fn installed(&self, prefix: &str, scope: Scope) -> Result<Vec<Installed>, NEVec<ServiceError>> {
        let folders = [self.units(scope), self.folders(scope).state.clone()].map(async |folder| self.read_folder(scope, &folder, prefix).await);
        let read = futures::future::join_all(folders).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
        Ok(read
            .into_iter()
            .flatten()
            .filter_map(|(path, bytes)| {
                let command = match FileKind::of(&path)? {
                    FileKind::PropertyList => launchd::property_list::command(&bytes),
                    FileKind::Service => str::from_utf8(&bytes).ok().and_then(systemd::unit_file::command),
                    FileKind::Timer | FileKind::Environment => Some(BTreeSet::new()),
                };
                Some(Installed { service: ServiceId::new(path.file_stem()?.to_str()?.to_owned(), scope), path, command })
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

    pub(crate) fn units(&self, scope: Scope) -> PathBuf {
        match (self.manager, scope) {
            (Manager::Launchd, Scope::User) => self.home.join("Library/LaunchAgents"),
            (Manager::Launchd, Scope::System) => PathBuf::from("/Library/LaunchDaemons"),
            (Manager::Systemd, Scope::User) => self.home.join(".config/systemd/user"),
            (Manager::Systemd, Scope::System) => PathBuf::from("/etc/systemd/system"),
        }
    }

    #[must_use]
    pub fn unit_path(&self, ServiceId { name, scope }: &ServiceId, start: Start) -> PathBuf {
        match (self.manager, start) {
            (Manager::Launchd, Start::Manual) => self.folders(*scope).state.join(format!("{name}.plist")),
            (Manager::Launchd, Start::Boot | Start::Login) => self.units(*scope).join(format!("{name}.plist")),
            (Manager::Systemd, _) => self.units(*scope).join(format!("{name}.service")),
        }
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
                let masked = self.manager == Manager::Systemd && target == Path::new("/dev/null") && matches!(FileKind::of(&path), Some(FileKind::Service | FileKind::Timer));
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
        path.to_str().map(str::to_owned).ok_or_else(|| self.unsupported(name, Field::Path, path.display().to_string()))
    }

    pub(crate) fn unsupported(&self, name: &str, field: Field, found: String) -> ServiceError { ServiceError::Unsupported { service: name.to_owned(), field, manager: self.manager, found } }

    pub async fn recover(&self, prefix: &str, bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> { crate::transaction::recover(self, prefix, bound).await }
}
