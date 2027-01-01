use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana_machine::files::{Content, Node};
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
    pub files: BTreeMap<PathBuf, Content>,
    pub program_files: BTreeMap<PathBuf, Node<[u8; 32]>>,
    pub services: BTreeMap<ServiceId, ServiceStatus>,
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
    pub async fn control(&self, id: &ServiceId, action: Control) -> Result<(), ServiceError> { self.control_with(id, action, async || Ok(())).await }

    pub async fn control_with<E: From<ServiceError>>(&self, id: &ServiceId, action: Control, before: impl AsyncFnOnce() -> Result<(), E>) -> Result<(), E> {
        let supervisor = self.supervisor(id.scope, id.scope.into()).await?;
        if action == Control::Restart {
            let status = supervisor.observe(&id.name).await?;
            self.overrides(id, Some(&status), &BTreeMap::new()).map_or(Ok(()), |paths| Err(ServiceError::Overridden { service: id.clone(), paths }))?;
            (!status.needs_reload).ok_or_else(|| ServiceError::Outdated { service: id.clone() })?;
        }
        before().await?;
        Ok(supervisor.control(&id.name, action).await?)
    }

    pub async fn stop(&self, ServiceId { name, scope }: &ServiceId) -> Result<ServiceStatus, ServiceError> { self.supervisor(*scope, (*scope).into()).await?.end(name, Ending::Stop).await }
    pub async fn processes(&self, ServiceId { name, scope }: &ServiceId) -> Result<BTreeSet<u32>, ServiceError> { self.supervisor(*scope, Privilege::User).await?.processes(name).await }
    pub async fn wait_until_ended(&self, ServiceId { name, scope }: &ServiceId) -> Result<ServiceStatus, ServiceError> { self.supervisor(*scope, Privilege::User).await?.wait_until_ended(name).await }

    pub async fn status(&self, ServiceId { name, scope }: &ServiceId) -> Result<Option<ServiceStatus>, ServiceError> {
        OptionFuture::from(self.connect(*scope, Privilege::User, None).await?.as_deref().map(|supervisor| supervisor.observe(name))).await.transpose()
    }

    pub async fn statuses(&self, scope: Scope, prefix: &str, login: Option<&str>) -> Result<Option<BTreeMap<ServiceId, ServiceStatus>>, ServiceError> {
        let login = login.filter(|_| scope == Scope::User);
        login.filter(|_| self.manager == Manager::Launchd).map_or(Ok(()), |login| Err(self.unsupported(prefix, Field::User, login.to_owned())))?;
        let privilege = login.map_or(Privilege::User, |_| Privilege::Root);
        let supervisor = self.connect(scope, privilege, login).await?;
        OptionFuture::from(supervisor.as_deref().map(|supervisor| supervisor.services(prefix))).await.transpose()
    }

    pub async fn services(&self, prefix: &str) -> Result<BTreeMap<ServiceId, ServiceStatus>, ServiceError> {
        let read = join_all(Scope::ALL.map(|scope| self.statuses(scope, prefix, None))).await;
        read.into_iter().map_ok(Option::unwrap_or_default).flatten_ok().collect()
    }

    pub(crate) async fn connect(&self, scope: Scope, privilege: Privilege, login: Option<&str>) -> Result<Option<Box<dyn Supervisor + '_>>, ServiceError> {
        match self.manager {
            Manager::Launchd => Ok(Some(Box::new(Domain::connect(self, scope).await?))),
            Manager::Systemd => Units::open(&self.machine, scope, privilege, &self.unit_folder(scope), login).await.map(|units| units.map::<Box<dyn Supervisor>, _>(|units| Box::new(units))),
        }
    }

    pub(crate) async fn supervisor(&self, scope: Scope, privilege: Privilege) -> Result<Box<dyn Supervisor + '_>, ServiceError> {
        self.connect(scope, privilege, None).await?.ok_or_else(|| self.offline(scope))
    }
}

// --- [HOST]

impl ServiceManager {
    pub async fn installed(&self, prefix: &str, scope: Scope) -> Result<Vec<InstalledService>, ServiceError> {
        let read = self.read_units(scope, prefix).await?.into_iter().filter_map(|(path, content)| {
            let (service, kind) = self.identify(&path).filter(|(id, _)| id.scope == scope)?;
            let command = match kind {
                FileKind::Service => content.bytes().and_then(systemd::command_words),
                FileKind::Plist => content.bytes().and_then(launchd::command_words),
                FileKind::Timer | FileKind::Env | FileKind::Record | FileKind::Logs | FileKind::Journal | FileKind::Link | FileKind::Programs => return None,
            };
            Some(InstalledService { service, path, command })
        });
        Ok(read.collect())
    }

    pub async fn observe(&self, prefix: &str, services: &[Service]) -> Result<Observation, NEVec<ServiceError>> {
        let observing = async |scope: Scope| {
            let (files, supervisor) = tokio::join!(self.read_units(scope, prefix), self.connect(scope, Privilege::User, None));
            let read = Observation { files: files?, ..Observation::default() };
            let Some(supervisor) = supervisor? else { return Ok(Observation { offline: BTreeSet::from([scope]), ..read }) };
            let (services, capabilities) = tokio::join!(supervisor.services(prefix), supervisor.capabilities());
            let (services, (open_file_limit, release)) = (services?, capabilities?);
            Ok::<_, ServiceError>(Observation { services, open_file_limit, release, ..read })
        };
        let uploads = services.iter().filter_map(|service| Some((service.id.scope, self.upload_paths(service)?)));
        let digested = async { Machine::LOCAL.contents::<[u8; 32]>(uploads.clone().map(|(_, (_, source))| source)).await };
        let (in_user, in_system, sources) = tokio::join!(Box::pin(observing(Scope::User)), Box::pin(observing(Scope::System)), digested);
        let both = |user: Observation, system: Observation| Observation {
            files: iter::chain(user.files, system.files).collect(),
            services: iter::chain(user.services, system.services).collect(),
            open_file_limit: user.open_file_limit,
            release: system.release.or(user.release),
            offline: iter::chain(user.offline, system.offline).collect(),
            ..Observation::default()
        };
        let observation = Validated::from(in_user).map2(Validated::from(in_system), both).ok()?;
        let claims = self.claims(&observation.files, &observation.program_files);
        let declared = services.iter().map(|service| self.program_files(service).map(|files| files.into_keys().map(|path| (claims.keeper(&service.id), path)).collect::<Vec<_>>()));
        let declared = declared.chain([Ok(uploads.map(|(scope, (copy, _))| (scope, copy)).collect())]).flatten_ok().collect::<Result<BTreeSet<_>, _>>()?;
        let paths = declared.iter().map(|(scope, path)| (*scope, path)).chain(claims.paths());
        let paths = grouped::<_, _, BTreeSet<_>>(paths.map(|(scope, path)| (scope, [path.as_path()])));
        let (records, program_files) = self.read_claims(paths).await?;
        Ok(Observation { files: iter::chain(observation.files, records).collect(), program_files, sources: sources.map_err(ServiceError::from)?, ..observation })
    }
}
