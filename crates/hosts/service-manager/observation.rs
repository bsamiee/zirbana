use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::OptionFuture;
use itertools::Itertools;
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana_machine::files::{Entry, Node};
use zirbana_machine::{Machine, Privilege};

use crate::collections::grouped;
use crate::errors::ServiceError;
use crate::launchd::{self, Domain};
use crate::manager::ServiceManager;
use crate::service::{FileKind, Service, ServiceId};
use crate::status::ServiceStatus;
use crate::supervision::{Field, Manager, Scope};
use crate::supervisor::{Control, Ending, Supervisor};
use crate::{systemd, units::Units};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct Observation {
    pub files: BTreeMap<PathBuf, Entry>,
    pub program_files: BTreeMap<PathBuf, Node<[u8; 32]>>,
    pub records: BTreeMap<PathBuf, Entry>,
    pub services: BTreeMap<ServiceId, ServiceStatus>,
    pub programs: BTreeMap<PathBuf, [u8; 32]>,
    pub sources: BTreeMap<PathBuf, [u8; 32]>,
    pub open_file_limit: Option<u64>,
    pub release: Option<u32>,
    pub offline: BTreeSet<Scope>,
}

impl Observation {
    pub(crate) fn status(&self, id: &ServiceId) -> Option<ServiceStatus> { (!self.offline.contains(&id.scope)).then(|| self.services.get(id).cloned().unwrap_or_default()) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledService {
    pub service: ServiceId,
    pub path: PathBuf,
    pub command: Option<BTreeSet<String>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SUPERVISORS]

impl ServiceManager {
    pub(crate) async fn connect(&self, scope: Scope, privilege: Privilege, login: Option<&str>) -> Result<Option<Box<dyn Supervisor + '_>>, ServiceError> {
        match self.manager {
            Manager::Launchd => Ok(Some(Box::new(Domain::connect(self, scope).await?))),
            Manager::Systemd => Units::open(&self.machine, scope, privilege, &self.unit_folder(scope), login).await.map(|units| units.map::<Box<dyn Supervisor>, _>(|units| Box::new(units))),
        }
    }

    pub(crate) async fn supervisor(&self, scope: Scope, privilege: Privilege) -> Result<Box<dyn Supervisor + '_>, ServiceError> {
        self.connect(scope, privilege, None).await?.ok_or_else(|| self.offline(scope))
    }

    pub async fn control(&self, id: &ServiceId, action: Control) -> Result<(), ServiceError> { self.control_with(id, action, async || Ok(())).await }

    pub async fn control_with<E: From<ServiceError>>(&self, ServiceId { name, scope }: &ServiceId, action: Control, before: impl AsyncFnOnce() -> Result<(), E>) -> Result<(), E> {
        let supervisor = self.supervisor(*scope, (*scope).into()).await?;
        before().await?;
        Ok(supervisor.control(name, action).await?)
    }

    pub async fn restart<E: From<ServiceError>>(&self, id: &ServiceId, before: impl AsyncFnOnce() -> Result<(), E>) -> Result<(), E> {
        let status = self.status(id).await?.unwrap_or_default();
        self.overrides(id, Some(&status), &BTreeMap::new()).map_or(Ok(()), |paths| Err(ServiceError::Overridden { service: id.clone(), paths }))?;
        (!status.needs_reload).ok_or_else(|| ServiceError::Outdated { service: id.clone() })?;
        self.control_with(id, Control::Restart, before).await
    }

    pub async fn stop(&self, ServiceId { name, scope }: &ServiceId) -> Result<ServiceStatus, ServiceError> { self.supervisor(*scope, (*scope).into()).await?.end(name, Ending::Stop).await }

    pub async fn processes(&self, ServiceId { name, scope }: &ServiceId) -> Result<BTreeSet<u32>, ServiceError> { self.supervisor(*scope, Privilege::User).await?.processes(name).await }

    pub async fn wait_until_ended(&self, ServiceId { name, scope }: &ServiceId) -> Result<ServiceStatus, ServiceError> { self.supervisor(*scope, Privilege::User).await?.wait_until_ended(name).await }

    pub async fn status(&self, ServiceId { name, scope }: &ServiceId) -> Result<Option<ServiceStatus>, ServiceError> {
        OptionFuture::from(self.connect(*scope, Privilege::User, None).await?.as_deref().map(|supervisor| supervisor.observe(name))).await.transpose()
    }

    pub async fn statuses(&self, scope: Scope, prefix: &str, login: Option<&str>) -> Result<Option<BTreeMap<String, ServiceStatus>>, ServiceError> {
        let login = login.filter(|_| scope == Scope::User);
        login.filter(|_| self.manager == Manager::Launchd).map_or(Ok(()), |login| Err(self.unsupported(prefix, Field::User, login.to_owned())))?;
        let privilege = login.map_or(Privilege::User, |_| Privilege::Root);
        let supervisor = self.connect(scope, privilege, login).await?;
        OptionFuture::from(supervisor.as_deref().map(|supervisor| supervisor.services(prefix))).await.transpose()
    }
}

// --- [HOST]

impl ServiceManager {
    pub async fn installed(&self, prefix: &str, scope: Scope) -> Result<Vec<InstalledService>, NEVec<ServiceError>> {
        let read = self.read_units(scope, prefix).await?.into_iter().filter_map(|(path, entry)| {
            let (service, _) = self.identify(&path).filter(|(id, kind)| id.scope == scope && matches!(kind, FileKind::Service | FileKind::Plist))?;
            Some(InstalledService { service, path, command: self.command_words(&entry) })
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

    pub async fn observe(&self, prefix: &str, services: &[Service]) -> Result<Observation, NEVec<ServiceError>> {
        let observing = async |scope: Scope| {
            let uploads = services.iter().filter(|service| service.id.scope == scope).filter_map(|service| self.upload_paths(service));
            let (programs, sources) = uploads.map(|(program, source)| (program, source.clone())).unzip();
            let digested = async |machine: Machine, files: BTreeSet<PathBuf>| machine.contents::<[u8; 32]>(files.iter().map(PathBuf::as_path)).await;
            let (files, supervisor, programs, sources) = tokio::join!(
                self.read_units(scope, prefix),
                self.connect(scope, Privilege::User, None),
                digested(self.machine.with_privilege(scope.into()), programs),
                digested(Machine::LOCAL, sources),
            );
            let read = Observation { files: files?, programs: programs?, sources: sources?, ..Observation::default() };
            let Some(supervisor) = supervisor? else { return Ok(Observation { offline: BTreeSet::from([scope]), ..read }) };
            let (services, limit, release) = tokio::join!(supervisor.services(prefix), supervisor.open_file_limit(), supervisor.release());
            let services = services?.into_iter().map(|(name, status)| (ServiceId::new(name, scope), status)).collect();
            Ok::<_, ServiceError>(Observation { services, open_file_limit: limit?.filter(|_| scope == Scope::User), release: release?, ..read })
        };
        let (in_user, in_system) = tokio::join!(Box::pin(observing(Scope::User)), Box::pin(observing(Scope::System)));
        let both = |user: Observation, system: Observation| Observation {
            files: iter::chain(user.files, system.files).collect(),
            services: iter::chain(user.services, system.services).collect(),
            programs: iter::chain(user.programs, system.programs).collect(),
            sources: iter::chain(user.sources, system.sources).collect(),
            open_file_limit: user.open_file_limit,
            release: system.release.or(user.release),
            offline: iter::chain(user.offline, system.offline).collect(),
            ..Observation::default()
        };
        let observation = Validated::from(in_user).map2(Validated::from(in_system), both).ok()?;
        let declared = services.iter().map(|service| self.program_files(service).map(|files| files.into_keys().map(move |path| (service.id.scope, path))));
        let declared = declared.flatten_ok().collect::<Result<BTreeSet<_>, _>>()?;
        let claims = self.claims(&observation.files, &observation.program_files);
        let paths = declared.iter().map(|(scope, path)| (*scope, path)).chain(claims.paths());
        let paths = grouped::<_, _, BTreeSet<_>>(paths.map(|(scope, path)| (scope, [path.as_path()])));
        let (records, program_files) = self.read_claims(paths).await?;
        Ok(Observation { program_files, records, ..observation })
    }
}
