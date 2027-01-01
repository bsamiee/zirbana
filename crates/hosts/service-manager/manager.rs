use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use futures::FutureExt;
use futures::future::LocalBoxFuture;
use itertools::iproduct;
use nonempty_collections::NEVec;
use zirbana_machine::{Machine, files::Content};

use crate::errors::ServiceError;
use crate::service::{FileKind, Service, ServiceId};
use crate::supervision::{Field, Manager, Scope, Start};
use crate::units::{self, UnitName, UnitType};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folders {
    pub working: PathBuf,
    pub state: PathBuf,
    pub programs: PathBuf,
    pub logs: PathBuf,
}

impl From<PathBuf> for Folders {
    fn from(working: PathBuf) -> Self {
        let [state, programs, logs] = ["services", "programs", "logs"].map(|folder| working.join(folder));
        Self { working, state, programs, logs }
    }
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
    pub const fn new(machine: Machine, home: PathBuf, user: Folders, system: Folders) -> Self {
        let manager = if machine.is_local() { Manager::LOCAL } else { Manager::Systemd };
        Self { machine, manager, home, user, system }
    }

    pub const fn group<'run>(&'run self, prefix: &'run str) -> ServiceGroup<'run> { ServiceGroup { manager: self, prefix, is_selected: &|_| true, bound: const { NonZero::new(4).unwrap() } } }

    pub const fn folders(&self, scope: Scope) -> &Folders {
        match scope {
            Scope::User => &self.user,
            Scope::System => &self.system,
        }
    }

    pub fn owned_paths(&self, id: &ServiceId) -> BTreeMap<PathBuf, FileKind> {
        let (programs, record) = ((self.program_directory(id), FileKind::Programs), (self.record_path(id), FileKind::Record));
        match self.manager {
            Manager::Launchd => {
                let lists = [Start::Automatic, Start::Manual].map(|start| (self.unit_path(id, Some(start)), FileKind::Plist));
                lists.into_iter().chain([programs, record, (self.state_path(id, "logs"), FileKind::Logs)]).collect()
            }
            Manager::Systemd => {
                let folder = self.unit_folder(id.scope);
                let own = [(UnitType::Service, FileKind::Service), (UnitType::Timer, FileKind::Timer)].into_iter().flat_map(|(unit_type, kind)| {
                    let unit = UnitName::new(&id.name, unit_type);
                    [(folder.join(unit.to_string()), kind), (unit.link(&folder, &unit.install_target(id.scope)), FileKind::Link)]
                });
                own.chain([programs, record, (self.state_path(id, "env"), FileKind::Env)]).collect()
            }
        }
    }

    pub fn identify(&self, path: &Path) -> Option<(ServiceId, FileKind)> {
        iproduct!(Scope::ALL, [path.file_stem()?, path.file_name()?]).find_map(|(scope, name)| {
            let (id, Folders { state, programs, .. }) = (ServiceId::new(name.to_str()?.to_owned(), scope), self.folders(scope));
            let kind = if path == self.journal_path(&id) { FileKind::Journal } else { self.owned_paths(&id).remove(path)? };
            (kind != FileKind::Programs || programs != state).then_some((id, kind))
        })
    }

    pub fn log_path(&self, ServiceId { name, scope }: &ServiceId) -> PathBuf { self.folders(*scope).logs.join(format!("{name}.log")) }

    pub fn program_path(&self, service: &Service) -> Result<String, ServiceError> {
        self.upload_paths(service).map_or_else(|| Ok(service.program.clone()), |(copy, _)| self.text(&service.id.name, &copy))
    }

    pub(crate) fn unit_folder(&self, scope: Scope) -> PathBuf {
        match (self.manager, scope) {
            (Manager::Launchd, Scope::User) => self.home.join("Library/LaunchAgents"),
            (Manager::Launchd, Scope::System) => PathBuf::from("/Library/LaunchDaemons"),
            (Manager::Systemd, Scope::User) => self.home.join(units::USER_UNITS),
            (Manager::Systemd, Scope::System) => PathBuf::from(units::SYSTEM_UNITS),
        }
    }

    pub(crate) fn unit_path(&self, id: &ServiceId, start: Option<Start>) -> PathBuf {
        match (self.manager, start) {
            (Manager::Launchd, Some(Start::Manual) | None) => self.state_path(id, "plist"),
            (Manager::Launchd, Some(Start::Automatic)) => self.unit_folder(id.scope).join(format!("{}.plist", id.name)),
            (Manager::Systemd, _) => self.unit_folder(id.scope).join(format!("{}.service", id.name)),
        }
    }

    pub(crate) fn state_path(&self, ServiceId { name, scope }: &ServiceId, extension: &str) -> PathBuf { self.folders(*scope).state.join(format!("{name}.{extension}")) }
    pub(crate) fn record_path(&self, id: &ServiceId) -> PathBuf { self.record_folder(id.scope).join(format!("{}.record", id.name)) }
    pub(crate) fn record_folder(&self, scope: Scope) -> PathBuf { self.folders(scope).state.join("records") }
    pub(crate) fn program_directory(&self, ServiceId { name, scope }: &ServiceId) -> PathBuf { self.folders(*scope).programs.join(name) }

    pub(crate) fn upload_paths<'service>(&self, Service { id, program, upload, .. }: &'service Service) -> Option<(PathBuf, &'service PathBuf)> {
        upload.as_ref().map(|source| (self.program_directory(id).join(Path::new(program).file_name().unwrap_or_default()), source))
    }

    pub(crate) async fn read_units(&self, scope: Scope, prefix: &str) -> Result<BTreeMap<PathBuf, Content>, ServiceError> {
        let owned = self.owned_paths(&ServiceId::new(prefix.to_owned(), scope));
        let folders = owned.iter().filter(|(_, kind)| **kind != FileKind::Programs).filter_map(|(path, _)| path.parent()).collect::<BTreeSet<_>>();
        Ok(self.machine.with_privilege(scope.into()).read_folders(folders, prefix).await?)
    }

    pub(crate) fn execution(&self, service: &Service) -> Result<(NEVec<String>, Option<String>), ServiceError> {
        let Service { id, arguments, working_directory, while_exists, trigger, .. } = service;
        let folder = working_directory.as_ref().or_else(|| (!trigger.is_scheduled()).then(|| &self.folders(id.scope).working));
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

    pub(crate) fn variables<'service>(&self, Service { environment, trigger, .. }: &'service Service) -> Option<BTreeMap<&'service str, &'service str>> {
        let declared = environment.iter().map(|(key, value)| (key.as_str(), value.as_str()));
        (!trigger.is_scheduled() || !environment.is_empty()).then(|| iter::chain([("PATH", self.manager.default_path())], declared).collect())
    }

    pub(crate) fn text(&self, name: &str, path: &Path) -> Result<String, ServiceError> {
        path.to_str().map(str::to_owned).ok_or_else(|| self.unsupported(name, Field::Text, path.display().to_string()))
    }

    pub(crate) fn unsupported(&self, name: &str, field: Field, value: String) -> ServiceError { ServiceError::Unsupported { service: name.to_owned(), field, manager: self.manager, value } }

    pub(crate) async fn while_locked<T: 'static, E: From<ServiceError> + 'static>(&self, locks: BTreeMap<Scope, PathBuf>, work: LocalBoxFuture<'_, Result<T, E>>) -> Result<T, E> {
        let locked = locks
            .into_iter()
            .rev()
            .fold(work, |work, (scope, lock)| async move { self.machine.with_privilege(scope.into()).while_locked(&lock, work).await.map_err(ServiceError::from)? }.boxed_local());
        locked.await
    }

    pub(crate) async fn uid(&self, login: Option<&str>) -> Result<u32, ServiceError> { Ok(self.machine.json("login UID", ["id", "-u"].into_iter().chain(login)).await?) }
    pub(crate) fn offline(&self, scope: Scope) -> ServiceError { ServiceError::Offline { manager: self.manager, scope, folder: self.unit_folder(scope) } }
}

#[derive(Clone, Copy, derive_more::Debug)]
pub struct ServiceGroup<'run> {
    pub manager: &'run ServiceManager,
    pub prefix: &'run str,
    #[debug(skip)]
    pub is_selected: &'run dyn Fn(&ServiceId) -> bool,
    pub bound: NonZero<usize>,
}

impl ServiceGroup<'_> {
    pub(crate) fn owns(&self, name: &str) -> bool {
        match (self.prefix.ends_with('.'), name.strip_prefix(self.prefix).map(str::as_bytes)) {
            (false, Some([])) => name.split('.').all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'@' | b':'))),
            (true, Some([b'a'..=b'z', rest @ ..])) => rest.iter().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-')),
            (false, Some(_)) | (true, Some([] | [_, ..])) | (_, None) => false,
        }
    }

    pub(crate) fn identify(&self, path: &Path) -> Option<(ServiceId, FileKind)> { self.manager.identify(path).filter(|(id, _)| self.owns(&id.name)) }
    pub(crate) fn selected<'id>(&self, ids: impl IntoIterator<Item = &'id ServiceId>) -> BTreeSet<&'id str> { ids.into_iter().filter(|id| (self.is_selected)(id)).map(|id| id.name.as_str()).collect() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Manager {
    pub(crate) fn login(self, user: Option<&str>) -> impl Iterator<Item = &str> {
        let switch: &[&str] = match self {
            Self::Launchd => &["sudo", "-n", "-H", "-u"],
            Self::Systemd => &["runuser", "--user"],
        };
        user.into_iter().flat_map(move |user| switch.iter().copied().chain([user, "--"]))
    }
}
