use core::future::pending;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use nonempty_collections::NEVec;
use zirbana_machine::{Machine, commands::Privilege, files::Entry};

use crate::service::{FileKind, Service, ServiceId};
use crate::status::ServiceStatus;
use crate::supervision::{Field, Manager, Scope, Signal, Start};
use crate::{errors::ServiceError, launchd::Domain};
use crate::{launchd, systemd, systemd::bus::Bus};

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub(crate) trait Supervisor: Send + Sync {
    async fn services(&self, prefix: &str, installed: BTreeSet<String>) -> Result<BTreeMap<String, ServiceStatus>, ServiceError>;

    async fn status(&self, name: &str) -> Result<ServiceStatus, ServiceError>;

    async fn ended(&self, _: &str) { pending().await }

    async fn open_file_limit(&self) -> Result<Option<u64>, ServiceError> { Ok(None) }

    async fn reload(&self) -> Result<(), ServiceError> { Ok(()) }

    async fn start(&self, name: &str, restart: bool) -> Result<(), ServiceError>;

    async fn stop(&self, name: &str, retired: bool) -> Result<(), ServiceError>;

    async fn control(&self, name: &str, action: Control) -> Result<(), ServiceError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folders {
    pub working: PathBuf,
    pub state: PathBuf,
    pub programs: PathBuf,
    pub logs: PathBuf,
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

#[derive(Debug, Clone)]
pub struct ServiceManager {
    pub machine: Machine,
    pub manager: Manager,
    pub home: PathBuf,
    pub user: Folders,
    pub system: Folders,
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

    // --- [CONNECTION]

    pub(crate) async fn connect(&self, scope: Scope, privilege: Privilege, login: Option<&str>) -> Result<Option<Box<dyn Supervisor + '_>>, ServiceError> {
        match self.manager {
            Manager::Launchd => Ok(Some(Box::new(Domain::connect(self, scope).await?))),
            Manager::Systemd => Bus::connect(&self.machine, scope, privilege, &self.unit_folder(scope), login).await.map(|connection| connection.map::<Box<dyn Supervisor>, _>(|bus| Box::new(bus))),
        }
    }

    pub async fn control(&self, id: &ServiceId, action: Control) -> Result<(), ServiceError> { self.control_with(id, action, async || Ok(())).await }

    pub async fn control_with<E: From<ServiceError>>(&self, ServiceId { name, scope }: &ServiceId, action: Control, before: impl AsyncFnOnce() -> Result<(), E>) -> Result<(), E> {
        let supervisor = self.connect(*scope, (*scope).into(), None).await?;
        let supervisor = supervisor.ok_or_else(|| self.offline(*scope))?;
        before().await?;
        Ok(supervisor.control(name, action).await?)
    }

    pub async fn resume(&self, ServiceId { name, scope }: &ServiceId) -> Result<(), ServiceError> {
        let supervisor = self.connect(*scope, (*scope).into(), None).await?;
        supervisor.ok_or_else(|| self.offline(*scope))?.start(name, false).await
    }

    pub(crate) fn offline(&self, scope: Scope) -> ServiceError { ServiceError::Offline { manager: self.manager, scope, folder: self.unit_folder(scope) } }

    // --- [FILES]

    pub fn files(&self, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
        match self.manager {
            Manager::Launchd => launchd::render_job(self, service),
            Manager::Systemd => systemd::render_units(self, service),
        }
    }

    pub async fn installed(&self, prefix: &str, scope: Scope) -> Result<Vec<InstalledService>, NEVec<ServiceError>> {
        let read = self.read_units(scope, prefix).await?.into_iter().filter_map(|(path, entry)| match self.identify(scope, &path)? {
            (service, FileKind::Service | FileKind::Plist) => Some(InstalledService { service, path, command: self.command_words(&entry) }),
            _ => None,
        });
        Ok(read.collect())
    }

    pub(crate) fn command_words(&self, unit: &Entry) -> Option<BTreeSet<String>> {
        match (self.manager, unit) {
            (Manager::Launchd, Entry::File(bytes)) => launchd::command_words(bytes),
            (Manager::Systemd, Entry::File(bytes)) => systemd::command_words(bytes),
            (Manager::Launchd | Manager::Systemd, Entry::Link(_)) => None,
        }
    }

    #[must_use]
    pub const fn folders(&self, scope: Scope) -> &Folders {
        match scope {
            Scope::User => &self.user,
            Scope::System => &self.system,
        }
    }

    fn unit_folder(&self, scope: Scope) -> PathBuf {
        match (self.manager, scope) {
            (Manager::Launchd, Scope::User) => self.home.join("Library/LaunchAgents"),
            (Manager::Launchd, Scope::System) => PathBuf::from("/Library/LaunchDaemons"),
            (Manager::Systemd, Scope::User) => self.home.join(".config/systemd/user"),
            (Manager::Systemd, Scope::System) => PathBuf::from("/etc/systemd/system"),
        }
    }

    #[must_use]
    pub fn unit_path(&self, id: &ServiceId, start: Start) -> PathBuf {
        match (self.manager, start) {
            (Manager::Launchd, Start::Manual) => self.state_path(id, "plist"),
            (Manager::Launchd, Start::Boot | Start::Login) => self.unit_folder(id.scope).join(format!("{}.plist", id.name)),
            (Manager::Systemd, _) => self.unit_folder(id.scope).join(format!("{}.service", id.name)),
        }
    }

    #[must_use]
    pub fn owned_paths(&self, id: &ServiceId) -> BTreeMap<PathBuf, FileKind> {
        let (unit, programs) = (self.unit_path(id, Start::Login), (self.program_directory(id), FileKind::Programs));
        match self.manager {
            Manager::Launchd => [programs, (unit, FileKind::Plist), (self.unit_path(id, Start::Manual), FileKind::Plist), (self.state_path(id, "logs"), FileKind::Logs)].into(),
            Manager::Systemd => {
                let timer = unit.with_extension("timer");
                let links = [&unit, &timer].map(|unit| (systemd::wants_link(unit, id.scope), FileKind::Link));
                links.into_iter().chain([programs, (unit, FileKind::Service), (timer, FileKind::Timer), (self.state_path(id, "env"), FileKind::Env)]).collect()
            }
        }
    }

    #[must_use]
    pub fn identify(&self, scope: Scope, path: &Path) -> Option<(ServiceId, FileKind)> {
        let folders = self.folders(scope);
        let id = ServiceId::new(path.file_stem()?.to_str()?.to_owned(), scope);
        let kind = match FileKind::of(path) {
            Some(FileKind::Journal) if path.parent()? == folders.state => Some(FileKind::Journal),
            _ => self.owned_paths(&id).remove(path),
        };
        match kind {
            Some(kind) => Some((id, kind)),
            None if folders.programs != folders.state && path.parent()? == folders.programs => Some((ServiceId::new(path.file_name()?.to_str()?.to_owned(), scope), FileKind::Programs)),
            None => None,
        }
    }

    pub(crate) fn state_path(&self, ServiceId { name, scope }: &ServiceId, extension: &str) -> PathBuf { self.folders(*scope).state.join(format!("{name}.{extension}")) }

    pub(crate) fn program_directory(&self, ServiceId { name, scope }: &ServiceId) -> PathBuf { self.folders(*scope).programs.join(name) }

    #[must_use]
    pub fn log_path(&self, ServiceId { name, scope }: &ServiceId) -> PathBuf { self.folders(*scope).logs.join(format!("{name}.log")) }

    pub(crate) fn upload_paths<'service>(&self, Service { id, program, upload, .. }: &'service Service) -> Option<(PathBuf, &'service PathBuf)> {
        upload.as_ref().map(|source| (self.program_directory(id).join(Path::new(program).file_name().unwrap_or_default()), source))
    }

    pub(crate) fn execution(&self, service: &Service) -> Result<(String, Option<String>), ServiceError> {
        let Service { id, working_directory, schedule, .. } = service;
        let program = self.program_path(service)?;
        let folder = working_directory.as_ref().or_else(|| schedule.is_none().then(|| &self.folders(id.scope).working));
        Ok((program, folder.map(|folder| self.text(&id.name, folder)).transpose()?))
    }

    pub fn program_path(&self, service: &Service) -> Result<String, ServiceError> {
        self.upload_paths(service).map_or_else(|| Ok(service.program.clone()), |(copy, _)| self.text(&service.id.name, &copy))
    }

    pub(crate) async fn read_units(&self, scope: Scope, prefix: &str) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
        let owned = self.owned_paths(&ServiceId::new(prefix.to_owned(), scope));
        let folders = owned.iter().filter(|(_, kind)| **kind != FileKind::Programs).filter_map(|(path, _)| path.parent()).collect::<BTreeSet<_>>();
        Ok(self.machine.read_folders(folders, prefix, scope.into()).await?)
    }

    pub(crate) fn variables<'service>(&self, Service { environment, schedule, .. }: &'service Service) -> Option<BTreeMap<&'service str, &'service str>> {
        let stated = environment.iter().map(|(key, value)| (key.as_str(), value.as_str()));
        (schedule.is_none() || !environment.is_empty()).then(|| core::iter::chain([("PATH", self.manager.default_path())], stated).collect())
    }

    pub(crate) fn text(&self, name: &str, path: &Path) -> Result<String, ServiceError> {
        path.to_str().map(str::to_owned).ok_or_else(|| self.unsupported(name, Field::Text, path.display().to_string()))
    }

    pub(crate) fn unsupported(&self, name: &str, field: Field, found: String) -> ServiceError { ServiceError::Unsupported { service: name.to_owned(), field, manager: self.manager, found } }
}
