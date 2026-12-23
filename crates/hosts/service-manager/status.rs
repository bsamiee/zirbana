use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::{StreamExt, future, stream};
use nonempty_collections::NEVec;
use serde::Deserialize;
use validated::Validated;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;

use crate::errors::ServiceError;
use crate::manager::{Manager, ServiceManager};
use crate::service::{Scope, Service, ServiceId};
use crate::{launchd, systemd, transaction};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProcessState {
    #[default]
    NotLoaded,
    Running {
        pid: NonZero<u32>,
    },
    Exited {
        code: u8,
    },
    Signalled {
        signal: NonZero<u8>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActiveState {
    Active,
    Activating,
    #[serde(alias = "refreshing")]
    Reloading,
    Deactivating,
    Inactive,
    Failed,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceStatus {
    pub process: ProcessState,
    pub active: Option<ActiveState>,
    pub enabled: Option<bool>,
    pub restarts: Option<u32>,
    pub needs_reload: bool,
    pub masked: bool,
    pub fragment: Option<PathBuf>,
    pub drop_ins: Vec<PathBuf>,
}

impl ServiceStatus {
    pub(crate) const fn is_active(&self) -> bool { matches!(self.active, Some(ActiveState::Active | ActiveState::Activating | ActiveState::Reloading)) }
}

#[derive(Debug, Default)]
pub struct Observation {
    pub files: BTreeMap<PathBuf, Vec<u8>>,
    pub services: BTreeMap<ServiceId, ServiceStatus>,
    pub digests: BTreeMap<PathBuf, [u8; 32]>,
    pub open_file_limit: Option<u64>,
    pub offline: BTreeSet<Scope>,
    pub interrupted: BTreeSet<PathBuf>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub async fn status(&self, scope: Scope, name: &str) -> Result<ServiceStatus, ServiceError> {
        match self.manager {
            Manager::Launchd => launchd::launchctl::status(self, scope, name).await,
            Manager::Systemd => systemd::manager::status(self, scope, name).await,
        }
    }

    pub async fn observe(&self, prefix: &str, services: &[Service], bound: NonZero<usize>) -> Result<Observation, NEVec<ServiceError>> {
        let folders = Scope::ALL.into_iter().flat_map(|scope| [self.units(scope), self.folders(scope).state.clone()].map(|folder| (scope, folder)));
        let filing = stream::iter(folders).map(async |(scope, folder)| self.read_folder(scope, &folder, prefix).await).buffer_unordered(bound.get()).collect::<Vec<_>>();
        let uploads = services.iter().filter_map(|service| self.upload(service).map(|upload| (service.id.scope, upload)));
        let digesting = stream::iter(uploads).map(async |(scope, (copy, source))| {
            let (copied, sourced) = future::join(self.machine.digest(&copy, scope.into()), Machine::Local.digest(&source, Privilege::User)).await;
            Validated::from(copied.map_err(ServiceError::from)).map2(Validated::from(sourced.map_err(ServiceError::from)), |held, stated| [(copy, held), (source, stated)])
        });
        let (folders_read, digests, interrupted) = future::join3(filing, digesting.buffer_unordered(bound.get()).collect::<Vec<_>>(), transaction::interrupted(self, prefix)).await;
        let digests = digests.into_iter().collect::<Validated<Vec<_>, _>>();
        let listing = async {
            let files = folders_read.into_iter().collect::<Validated<Vec<_>, _>>().ok()?.into_iter().flatten().collect::<BTreeMap<_, _>>();
            let limited = services.iter().any(|service| service.id.scope == Scope::User && service.limits.open_files.is_some());
            let (loaded, open_file_limit, offline) = match self.manager {
                Manager::Launchd => (launchd::launchctl::services(self, prefix, bound).await?, None, BTreeSet::new()),
                Manager::Systemd => systemd::manager::services(self, prefix, &files, limited).await?,
            };
            Ok::<_, NEVec<ServiceError>>((files, loaded, open_file_limit, offline))
        };
        validated(Box::pin(listing).await)
            .map3(digests, validated(interrupted), |(files, loaded, open_file_limit, offline), digested, interrupted| {
                let known = digested.into_iter().flatten().filter_map(|(path, digest)| Some((path, digest?))).collect();
                Observation { files, services: loaded, digests: known, open_file_limit, offline, interrupted }
            })
            .ok()
    }
}

fn validated<T>(result: Result<T, NEVec<ServiceError>>) -> Validated<T, ServiceError> {
    match result {
        Ok(value) => Validated::Good(value),
        Err(failures) => Validated::Fail(failures),
    }
}
