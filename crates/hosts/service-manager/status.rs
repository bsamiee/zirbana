use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::Serialize;
use validated::Validated;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::{Entry, Node};
use zirbana_terminal::process::ExitStatus;

use crate::errors::ServiceError;
use crate::manager::ServiceManager;
use crate::service::{FileKind, Service, ServiceId, grouped};
use crate::supervision::{Field, Manager, Scope};

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ServiceStatus {
    pub process: ProcessState,
    pub active: Option<ActiveState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub since: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub exited_at: Option<Timestamp>,
    pub enabled: Option<bool>,
    pub restarts: Option<u32>,
    pub finished: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    pub needs_reload: bool,
    pub masked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub next: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub last: Option<Timestamp>,
    pub fragment: Option<PathBuf>,
    pub drop_ins: Vec<PathBuf>,
}

impl ServiceStatus {
    #[must_use]
    pub fn is_active(&self) -> bool { self.active.map_or(self.process != ProcessState::NotLoaded, |state| matches!(state, ActiveState::Active | ActiveState::Activating | ActiveState::Reloading)) }

    #[must_use]
    pub fn needs_stop(&self) -> bool { self.is_active() || matches!(self.process, ProcessState::Running { .. }) }
}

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
    pub async fn status(&self, scope: Scope, name: &str) -> Result<Option<ServiceStatus>, ServiceError> {
        OptionFuture::from(self.connect(scope, Privilege::User, None).await?.as_deref().map(|supervisor| supervisor.status(name))).await.transpose()
    }

    pub async fn statuses(&self, scope: Scope, prefix: &str, names: BTreeSet<String>, login: Option<&str>) -> Result<Option<BTreeMap<String, ServiceStatus>>, ServiceError> {
        let login = login.filter(|_| scope == Scope::User);
        login.filter(|_| self.manager == Manager::Launchd).map_or(Ok(()), |login| Err(self.unsupported(prefix, Field::User, login.to_owned())))?;
        let privilege = login.map_or(Privilege::User, |_| Privilege::Root);
        let supervisor = self.connect(scope, privilege, login).await?;
        OptionFuture::from(supervisor.as_deref().map(|supervisor| supervisor.services(prefix, names))).await.transpose()
    }

    pub async fn observe(&self, prefix: &str, services: &[Service]) -> Result<Observation, NEVec<ServiceError>> {
        let observing = async |scope: Scope| {
            let wanted = || services.iter().filter(|service| service.id.scope == scope);
            let programs = wanted().filter_map(|service| self.program_path(service).ok()).map(PathBuf::from).filter(|program| program.is_absolute()).collect();
            let sources = wanted().filter_map(|service| service.upload.clone()).collect();
            let digested = async |machine: &Machine, privilege: Privilege, files: BTreeSet<PathBuf>| {
                let reading = (!files.is_empty()).then(|| machine.digests(files.iter().map(PathBuf::as_path), privilege));
                OptionFuture::from(reading).await.transpose().map(Option::unwrap_or_default)
            };
            let (files, supervisor, held, stated) = tokio::join!(
                self.read_units(scope, prefix),
                self.connect(scope, Privilege::User, None),
                digested(&self.machine, scope.into(), programs),
                digested(&Machine::Local, Privilege::User, sources),
            );
            let (files, supervisor, digests) = (files?, supervisor?, iter::chain(held?, stated?).collect());
            let installed = files.keys().filter_map(|path| self.identify(scope, path)).filter(|(_, kind)| matches!(kind, FileKind::Service | FileKind::Plist)).map(|(id, _)| id.name).collect();
            let (offline, loaded, open_file_limit) = match &supervisor {
                None => (BTreeSet::from([scope]), BTreeMap::new(), None),
                Some(supervisor) => {
                    let limit = OptionFuture::from((scope == Scope::User && wanted().any(|service| service.limits.files.is_some())).then(|| supervisor.open_file_limit()));
                    let (loaded, limit) = tokio::join!(supervisor.services(prefix, installed), limit);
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
