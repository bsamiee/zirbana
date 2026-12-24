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
use crate::launchd::launchctl::Domain;
use crate::service::{FileKind, Service, ServiceId};
use crate::status::ServiceStatus;
use crate::supervision::{Scope, Signal, Start};
use crate::systemd::bus::Bus;
use crate::{launchd, systemd};

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub(crate) trait Supervisor: Send + Sync {
    async fn services(&self, prefix: &str, installed: BTreeSet<String>) -> Result<BTreeMap<String, ServiceStatus>, ServiceError>;

    async fn status(&self, name: &str) -> Result<ServiceStatus, ServiceError>;

    async fn open_file_limit(&self) -> Result<Option<u64>, ServiceError> { Ok(None) }

    async fn reload(&self) -> Result<(), ServiceError> { Ok(()) }

    async fn start(&self, name: &str, restart: bool) -> Result<(), ServiceError>;

    async fn stop(&self, name: &str, retired: bool) -> Result<(), ServiceError>;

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
    pub const fn default_path(self) -> &'static str {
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
pub struct InstalledService {
    pub service: ServiceId,
    pub path: PathBuf,
    pub command: Option<BTreeSet<String>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONNECTION]

impl ServiceManager {
    #[must_use]
    pub const fn new(machine: Machine, home: PathBuf, user: Folders, system: Folders) -> Self {
        let manager = match machine {
            Machine::Local => Manager::LOCAL,
            Machine::Ssh(_) => Manager::Systemd,
        };
        Self { machine, manager, home, user, system }
    }

    pub(crate) async fn connect(&self, scope: Scope, privilege: Privilege) -> Result<Option<Box<dyn Supervisor + '_>>, ServiceError> {
        Ok(match self.manager {
            Manager::Launchd => Some(Box::new(Domain::connect(self, scope).await?)),
            Manager::Systemd => Bus::connect(&self.machine, scope, privilege).await?.map(|bus| Box::new(bus) as Box<dyn Supervisor>),
        })
    }

    pub async fn control(&self, ServiceId { name, scope }: &ServiceId, action: Control) -> Result<(), ServiceError> {
        let supervisor = self.connect(*scope, (*scope).into()).await?;
        supervisor.ok_or_else(|| ServiceError::Offline { manager: self.manager, scope: *scope })?.control(name, action).await
    }

    pub async fn logs(&self, service: &ServiceId, tail: usize, follow: bool) -> Result<BoxStream<'static, Result<Bytes, MachineError>>, ServiceError> {
        let ServiceId { name, scope } = service;
        let lines = tail.to_string();
        let words = match self.manager {
            Manager::Launchd => ["tail", "-n", &lines].into_iter().chain(follow.then_some("-F")).map(str::to_owned).chain([self.text(name, &self.log_path(service))?]).collect::<Vec<_>>(),
            Manager::Systemd => {
                let words = ["journalctl", "--no-pager", "--output=json", "--lines", &lines, "--unit"].map(str::to_owned).into_iter().chain([format!("{name}.service")]);
                words.chain(follow.then(|| "--follow".to_owned())).chain((*scope == Scope::User).then(|| "--user".to_owned())).collect()
            }
        };
        Ok(self.machine.stream(words, (*scope).into()).await?)
    }
}

// --- [FILES]

impl ServiceManager {
    pub fn files(&self, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
        match self.manager {
            Manager::Launchd => launchd::service(self, service),
            Manager::Systemd => systemd::service(self, service),
        }
    }

    pub async fn installed(&self, prefix: &str, scope: Scope) -> Result<Vec<InstalledService>, NEVec<ServiceError>> {
        let read = self.read_units(scope, prefix).await?.into_iter().filter_map(|(path, entry)| {
            let command = match (FileKind::of(&path)?, entry) {
                (FileKind::Service, Entry::File(bytes)) => systemd::command(&bytes),
                (FileKind::Plist, Entry::File(bytes)) => launchd::command(&bytes),
                (_, Entry::File(_)) => Some(BTreeSet::new()),
                (_, Entry::Link(target)) if is_mask(&target) => None,
                (_, Entry::Link(_)) => return None,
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

    #[must_use]
    pub fn unit_path(&self, id: &ServiceId, start: Start) -> PathBuf {
        let ServiceId { name, scope } = id;
        match (self.manager, scope, start) {
            (Manager::Launchd, _, Start::Manual) => self.state_path(id, "plist"),
            (Manager::Launchd, Scope::User, _) => self.home.join(format!("Library/LaunchAgents/{name}.plist")),
            (Manager::Launchd, Scope::System, _) => PathBuf::from(format!("/Library/LaunchDaemons/{name}.plist")),
            (Manager::Systemd, Scope::User, _) => self.home.join(format!(".config/systemd/user/{name}.service")),
            (Manager::Systemd, Scope::System, _) => PathBuf::from(format!("/etc/systemd/system/{name}.service")),
        }
    }

    pub(crate) fn owned_paths(&self, id: &ServiceId) -> Vec<PathBuf> {
        let unit = self.unit_path(id, Start::Login);
        match self.manager {
            Manager::Launchd => vec![unit, self.unit_path(id, Start::Manual), self.state_path(id, "logs")],
            Manager::Systemd => {
                let timer = unit.with_extension("timer");
                vec![systemd::link(&unit, id.scope), systemd::link(&timer, id.scope), unit, timer, self.state_path(id, "env")]
            }
        }
    }

    pub(crate) fn state_path(&self, ServiceId { name, scope }: &ServiceId, extension: &str) -> PathBuf { self.folders(*scope).state.join(format!("{name}.{extension}")) }

    pub(crate) fn uploads(&self, ServiceId { name, scope }: &ServiceId) -> PathBuf { self.folders(*scope).programs.join(name) }

    #[must_use]
    pub fn log_path(&self, ServiceId { name, scope }: &ServiceId) -> PathBuf { self.folders(*scope).logs.join(format!("{name}.log")) }

    pub(crate) fn upload(&self, service: &Service) -> Option<(PathBuf, PathBuf)> { service.upload.as_ref().map(|source| (self.uploads(&service.id).join(&service.program), source.clone())) }

    pub(crate) fn execution(&self, service: &Service) -> Result<(String, Option<String>), ServiceError> {
        let Service { id, program, working_directory, schedule, .. } = service;
        let program = self.upload(service).map_or_else(|| Ok(program.clone()), |(copy, _)| self.text(&id.name, &copy))?;
        let folder = working_directory.as_ref().or_else(|| schedule.is_none().then(|| &self.folders(id.scope).working));
        Ok((program, folder.map(|folder| self.text(&id.name, folder)).transpose()?))
    }

    pub(crate) async fn read_units(&self, scope: Scope, prefix: &str) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
        let owned = self.owned_paths(&ServiceId::new(prefix.to_owned(), scope));
        let folders = owned.iter().filter_map(|path| path.parent()).chain([self.folders(scope).state.as_path()]).collect::<BTreeSet<_>>();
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

pub(crate) fn is_mask(target: &Path) -> bool { target == Path::new("/dev/null") }
