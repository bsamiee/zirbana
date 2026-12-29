use core::{future::pending, iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use futures::FutureExt;
use futures::future::LocalBoxFuture;
use nonempty_collections::NEVec;
use tokio::time::sleep;
use zirbana_machine::{Machine, commands::Privilege, files::Entry};

use crate::service::{Activation, FileKind, Service, ServiceId};
use crate::status::{ProcessState, ServiceStatus};
use crate::supervision::{Field, Manager, Scope, ServiceReload, Signal};
use crate::{errors::ServiceError, launchd::Domain};
use crate::{launchd, systemd, systemd::bus::Bus};

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub(crate) trait Supervisor: Send + Sync {
    async fn services(&self, prefix: &str, installed: BTreeSet<String>) -> Result<BTreeMap<String, ServiceStatus>, ServiceError>;

    async fn status(&self, name: &str) -> Result<ServiceStatus, ServiceError>;

    async fn processes(&self, name: &str) -> Result<BTreeSet<u32>, ServiceError> {
        Ok(match self.status(name).await?.process {
            ProcessState::Running { pid } => BTreeSet::from([pid.get()]),
            ProcessState::NotLoaded | ProcessState::Ended(_) => BTreeSet::new(),
        })
    }

    async fn ended(&self, _: &str) { pending().await }

    async fn wait_until_ended(&self, name: &str) -> Result<ServiceStatus, ServiceError> {
        loop {
            let status = self.status(name).await?;
            if !matches!(status.process, ProcessState::Running { .. }) {
                break Ok(status);
            }
            sleep(Duration::from_secs(1)).await;
        }
    }

    async fn open_file_limit(&self) -> Result<Option<u64>, ServiceError> { Ok(None) }

    async fn reload_units(&self) -> Result<(), ServiceError> { Ok(()) }

    async fn reload(&self, name: &str, reload: &ServiceReload, within: Duration) -> Result<(), ServiceError>;

    async fn start(&self, name: &str) -> Result<(), ServiceError>;

    async fn restart(&self, name: &str) -> Result<(), ServiceError>;

    async fn stop(&self, name: &str) -> Result<(), ServiceError>;

    async fn retire(&self, name: &str) -> Result<(), ServiceError> { self.stop(name).await }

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
    Resume,
    Stop,
    Enable,
    Disable,
    Freeze,
    Thaw,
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

    pub async fn processes(&self, ServiceId { name, scope }: &ServiceId) -> Result<BTreeSet<u32>, ServiceError> {
        let supervisor = self.connect(*scope, Privilege::User, None).await?;
        supervisor.ok_or_else(|| self.offline(*scope))?.processes(name).await
    }

    pub async fn wait_until_ended(&self, ServiceId { name, scope }: &ServiceId) -> Result<ServiceStatus, ServiceError> {
        let supervisor = self.connect(*scope, Privilege::User, None).await?;
        supervisor.ok_or_else(|| self.offline(*scope))?.wait_until_ended(name).await
    }

    pub(crate) async fn while_locked<E: From<ServiceError> + 'static>(&self, locks: BTreeMap<Scope, PathBuf>, work: LocalBoxFuture<'_, Result<(), E>>) -> Result<(), E> {
        let locked = locks
            .into_iter()
            .rev()
            .fold(work, |held, (scope, lock)| async move { self.machine.while_locked(&lock, scope.into(), held, |source| ServiceError::from(source).into()).await }.boxed_local());
        locked.await
    }

    pub(crate) async fn uid(&self, login: Option<&str>) -> Result<u32, ServiceError> {
        let printed = self.machine.exec(["id", "-u"].into_iter().chain(login), &[], Privilege::User).await?;
        Ok(self.machine.decode("login UID", &printed)?)
    }

    pub(crate) fn offline(&self, scope: Scope) -> ServiceError { ServiceError::Offline { manager: self.manager, scope, folder: self.unit_folder(scope) } }

    // --- [FILES]

    pub fn files(&self, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
        service.unsupported(self.manager).next().map_or(Ok(()), |(field, found)| Err(self.unsupported(&service.id.name, field, found)))?;
        self.render(service)
    }

    pub(crate) fn render(&self, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
        let units = match self.manager {
            Manager::Launchd => launchd::render_job(self, service),
            Manager::Systemd => systemd::render_units(self, service),
        }?;
        Ok(units.into_iter().chain(self.file_record(service)?).collect())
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

    pub(crate) fn unit_folder(&self, scope: Scope) -> PathBuf {
        match (self.manager, scope) {
            (Manager::Launchd, Scope::User) => self.home.join("Library/LaunchAgents"),
            (Manager::Launchd, Scope::System) => PathBuf::from("/Library/LaunchDaemons"),
            (Manager::Systemd, Scope::User) => self.home.join(".config/systemd/user"),
            (Manager::Systemd, Scope::System) => PathBuf::from("/etc/systemd/system"),
        }
    }

    #[must_use]
    pub fn unit_path(&self, id: &ServiceId, start: Activation) -> PathBuf {
        match (self.manager, start) {
            (Manager::Launchd, Activation::OnRequest | Activation::Stopped) => self.state_path(id, "plist"),
            (Manager::Launchd, Activation::Automatic) => self.unit_folder(id.scope).join(format!("{}.plist", id.name)),
            (Manager::Systemd, _) => self.unit_folder(id.scope).join(format!("{}.service", id.name)),
        }
    }

    #[must_use]
    pub fn owned_paths(&self, id: &ServiceId) -> BTreeMap<PathBuf, FileKind> {
        let unit = self.unit_path(id, Activation::Automatic);
        let (programs, record) = ((self.program_directory(id), FileKind::Programs), (self.record_path(id), FileKind::Record));
        match self.manager {
            Manager::Launchd => [programs, record, (unit, FileKind::Plist), (self.unit_path(id, Activation::OnRequest), FileKind::Plist), (self.state_path(id, "logs"), FileKind::Logs)].into(),
            Manager::Systemd => {
                let timer = unit.with_extension("timer");
                let links = [&unit, &timer].map(|unit| (systemd::wants_link(unit, id.scope), FileKind::Link));
                links.into_iter().chain([programs, record, (unit, FileKind::Service), (timer, FileKind::Timer), (self.state_path(id, "env"), FileKind::Env)]).collect()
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

    pub(crate) fn execution(&self, service: &Service) -> Result<(NEVec<String>, Option<String>), ServiceError> {
        let Service { id, arguments, working_directory, while_exists, schedule, .. } = service;
        let folder = working_directory.as_ref().or_else(|| schedule.is_none().then(|| &self.folders(id.scope).working));
        let folder = folder.map(|folder| self.text(&id.name, folder)).transpose()?;
        let command = NEVec::from((self.program_path(service)?, arguments.clone()));
        let Some(anchor) = while_exists else { return Ok((command, folder)) };
        let (stop, unload, log) = match self.manager {
            Manager::Launchd => (":", r#"launchctl remove "$0""#, Some(self.log_path(id))),
            Manager::Systemd => (r#"systemctl "$scope" stop "$0.timer"; systemctl "$scope" clean --what=state "$0.timer""#, r#"systemctl "$scope" daemon-reload"#, None),
        };
        let script = format!(
            r#"
scope=--$1 anchor=$2
shift 2
test -e "$anchor" || {{
    {stop}
    until test "$1" = --; do rm -rf -- "$1"; shift; done
    exec {unload}
}}
until test "$1" = --; do shift; done
shift
exec "$@""#
        );
        let removed = self.owned_paths(id).into_keys().chain(log);
        let paths = iter::chain([anchor.clone()], removed).map(|path| self.text(&id.name, &path)).collect::<Result<Vec<_>, _>>()?;
        let guard = ["-c".to_owned(), script, id.name.clone(), id.scope.to_string()].into_iter().chain(paths).chain(["--".to_owned()]);
        Ok((NEVec::from(("/bin/sh".to_owned(), guard.chain(command).collect::<Vec<_>>())), folder))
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
        (schedule.is_none() || !environment.is_empty()).then(|| iter::chain([("PATH", self.manager.default_path())], stated).collect())
    }

    pub(crate) fn text(&self, name: &str, path: &Path) -> Result<String, ServiceError> {
        path.to_str().map(str::to_owned).ok_or_else(|| self.unsupported(name, Field::Text, path.display().to_string()))
    }

    pub(crate) fn unsupported(&self, name: &str, field: Field, found: String) -> ServiceError { ServiceError::Unsupported { service: name.to_owned(), field, manager: self.manager, found } }
}
