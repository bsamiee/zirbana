use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::{OptionFuture, join_all};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::Serialize;
use validated::Validated;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::Entry;
use zirbana_terminal::process::ExitStatus;

use crate::errors::ServiceError;
use crate::manager::ServiceManager;
use crate::service::{FileKind, Service, ServiceId};
use crate::supervision::Scope;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProcessState {
    #[default]
    NotLoaded,
    Running {
        pid: NonZero<u32>,
    },
    #[serde(untagged)]
    Ended(ExitStatus),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, strum::EnumString)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum ActiveState {
    Active,
    Activating,
    #[strum(serialize = "reloading", serialize = "refreshing")]
    Reloading,
    Deactivating,
    Inactive,
    Failed,
    Other,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ServiceStatus {
    pub process: ProcessState,
    pub active: Option<ActiveState>,
    pub enabled: Option<bool>,
    pub restarts: Option<u32>,
    pub needs_reload: bool,
    pub masked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last: Option<Timestamp>,
    pub fragment: Option<PathBuf>,
    pub drop_ins: Vec<PathBuf>,
}

impl ServiceStatus {
    #[must_use]
    pub fn is_active(&self) -> bool { self.active.map_or(self.process != ProcessState::NotLoaded, |state| matches!(state, ActiveState::Active | ActiveState::Activating | ActiveState::Reloading)) }

    #[must_use]
    pub fn is_armed(&self) -> bool { self.is_active() && self.enabled != Some(false) }
}

#[derive(Debug, Default)]
pub struct Observation {
    pub files: BTreeMap<PathBuf, Entry>,
    pub services: BTreeMap<ServiceId, ServiceStatus>,
    pub digests: BTreeMap<PathBuf, [u8; 32]>,
    pub open_file_limit: Option<u64>,
    pub offline: BTreeSet<Scope>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub async fn status(&self, scope: Scope, name: &str) -> Result<Option<ServiceStatus>, ServiceError> {
        OptionFuture::from(self.connect(scope, Privilege::User).await?.as_deref().map(|supervisor| supervisor.status(name))).await.transpose()
    }

    pub async fn observe(&self, prefix: &str, services: &[Service]) -> Result<Observation, NEVec<ServiceError>> {
        let observing = async |scope| {
            let wanted = || services.iter().filter(move |service| service.id.scope == scope);
            let (copies, sources) = wanted().filter_map(|service| self.upload(service)).unzip::<_, _, Vec<_>, Vec<_>>();
            let (files, supervisor, held, stated) = tokio::join!(
                self.read_units(scope, prefix),
                self.connect(scope, Privilege::User),
                self.machine.digests(copies.iter().map(PathBuf::as_path), false, scope.into()),
                Machine::Local.digests(sources.iter().map(PathBuf::as_path), false, Privilege::User),
            );
            let (files, supervisor) = (files?, supervisor?);
            let observed = Observation { digests: iter::chain(held?, stated?).collect(), ..Observation::default() };
            let Some(supervisor) = supervisor else { return Ok(Observation { files, offline: BTreeSet::from([scope]), ..observed }) };
            let units = files.keys().filter(|path| matches!(FileKind::of(path), Some(FileKind::Service | FileKind::Plist)));
            let installed = units.filter_map(|path| path.file_stem()?.to_str().map(str::to_owned)).collect();
            let limited = scope == Scope::User && wanted().any(|service| service.limits.files.is_some());
            let limit = OptionFuture::from(limited.then(|| supervisor.open_file_limit()));
            let (loaded, limit) = tokio::join!(supervisor.services(prefix, installed), limit);
            let loaded = loaded?.into_iter().map(|(name, status)| (ServiceId::new(name, scope), status)).collect();
            Ok::<_, ServiceError>(Observation { files, services: loaded, open_file_limit: limit.transpose()?.flatten(), ..observed })
        };
        let observed = join_all(Scope::ALL.map(observing)).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
        Ok(observed.into_iter().fold(Observation::default(), |mut whole, scope| {
            whole.files.extend(scope.files);
            whole.services.extend(scope.services);
            whole.digests.extend(scope.digests);
            whole.offline.extend(scope.offline);
            Observation { open_file_limit: whole.open_file_limit.or(scope.open_file_limit), ..whole }
        }))
    }
}
