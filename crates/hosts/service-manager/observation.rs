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
use crate::manager::ServiceManager;
use crate::service::{Service, ServiceId};
use crate::status::ServiceStatus;
use crate::supervision::{Field, Manager, Scope};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct Observation {
    pub files: BTreeMap<PathBuf, Entry>,
    pub program_files: BTreeMap<PathBuf, Node<[u8; 32]>>,
    pub records: BTreeMap<PathBuf, Entry>,
    pub services: BTreeMap<ServiceId, ServiceStatus>,
    pub digests: BTreeMap<PathBuf, [u8; 32]>,
    pub open_file_limit: Option<u64>,
    pub offline: BTreeSet<Scope>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub async fn status(&self, ServiceId { name, scope }: &ServiceId) -> Result<Option<ServiceStatus>, ServiceError> {
        OptionFuture::from(self.connect(*scope, Privilege::User, None).await?.as_deref().map(|supervisor| supervisor.status(name))).await.transpose()
    }

    pub async fn statuses(&self, scope: Scope, prefix: &str, login: Option<&str>) -> Result<Option<BTreeMap<String, ServiceStatus>>, ServiceError> {
        let login = login.filter(|_| scope == Scope::User);
        login.filter(|_| self.manager == Manager::Launchd).map_or(Ok(()), |login| Err(self.unsupported(prefix, Field::User, login.to_owned())))?;
        let privilege = login.map_or(Privilege::User, |_| Privilege::Root);
        let supervisor = self.connect(scope, privilege, login).await?;
        OptionFuture::from(supervisor.as_deref().map(|supervisor| supervisor.services(prefix))).await.transpose()
    }

    pub async fn observe(&self, prefix: &str, services: &[Service]) -> Result<Observation, NEVec<ServiceError>> {
        let observing = async |scope: Scope| {
            let declared = || services.iter().filter(|service| service.id.scope == scope);
            let copied = || declared().filter(|service| service.upload.is_some());
            let programs = copied().filter_map(|service| self.program_path(service).ok()).map(PathBuf::from).filter(|program| program.is_absolute()).collect();
            let sources = copied().filter_map(|service| service.upload.clone()).collect();
            let digested = async |machine: Machine, files: BTreeSet<PathBuf>| machine.contents::<[u8; 32]>(files.iter().map(PathBuf::as_path)).await;
            let (files, supervisor, installed, uploaded) = tokio::join!(
                self.read_units(scope, prefix),
                self.connect(scope, Privilege::User, None),
                digested(self.machine.with_privilege(scope.into()), programs),
                digested(Machine::LOCAL, sources),
            );
            let (files, supervisor, digests) = (files?, supervisor?, iter::chain(installed?, uploaded?).collect());
            let (offline, loaded, open_file_limit) = match &supervisor {
                None => (BTreeSet::from([scope]), BTreeMap::new(), None),
                Some(supervisor) => {
                    for service in declared() {
                        supervisor.unsupported(service).await?.map_or(Ok(()), |(field, value)| Err(self.unsupported(&service.id.name, field, value)))?;
                    }
                    let limit = OptionFuture::from((scope == Scope::User && declared().any(|service| service.limits.files.is_some())).then(|| supervisor.open_file_limit()));
                    let (loaded, limit) = tokio::join!(supervisor.services(prefix), limit);
                    (BTreeSet::new(), loaded?, limit.transpose()?.flatten())
                }
            };
            let loaded = loaded.into_iter().map(|(name, status)| (ServiceId::new(name, scope), status)).collect();
            Ok::<_, ServiceError>(Observation { files, services: loaded, digests, open_file_limit, offline, ..Observation::default() })
        };
        let (in_user, in_system) = tokio::join!(Box::pin(observing(Scope::User)), Box::pin(observing(Scope::System)));
        let both = |user: Observation, system: Observation| Observation {
            files: iter::chain(user.files, system.files).collect(),
            services: iter::chain(user.services, system.services).collect(),
            digests: iter::chain(user.digests, system.digests).collect(),
            open_file_limit: user.open_file_limit,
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
