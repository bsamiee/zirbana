use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use nonempty_collections::NEBTreeMap;
use serde::{Deserialize, Serialize};
use url::Host;
use zirbana::app::source::ImageDigest;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::names::Name;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Id, Kind, Origin, RecordedName, Segment};
use zirbana::values::SettingValue;
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_managed_databases::copies::{CopyOrder, Cutoff};
use zirbana_managed_databases::servers::Source;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::connection::{NamedPool, Tls};
use zirbana_provisioning::procedure::{Cause, Undo};
use zirbana_provisioning::record::{Record, Request};
use zirbana_reachability::paths::{self, Audience, Binding, Listener, Port, Transport, Trust};

use super::branches::ServerBranch;
use super::{Infrastructure, Outputs, Resource, Rewrite, Staged, Supplied};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MACHINES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Server {
    pub category: ServiceKind,
    pub on: BTreeSet<Id<{ Kind::Machine }>>,
    pub image: ImageDigest,
    pub major: Option<NonZero<u16>>,
    pub memory: Option<Size>,
    pub cpus: Option<Cpus>,
    pub volume: Option<Id<{ Kind::Volume }>>,
    pub settings: BTreeMap<String, SettingValue>,
    pub journal: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub fronts: BTreeSet<Address>,
}

// --- [SUPPLIERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostedServer {
    pub instance: RecordedName,
    pub resource: String,
    pub provider: HostedService,
    pub major: NonZero<u16>,
    pub consumers: BTreeSet<ComputeTarget>,
    pub origin: Origin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<ServerBranch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostedDetails {
    pub sources: Option<BTreeSet<Source>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub machines: BTreeMap<Id<{ Kind::Machine }>, AdmittedMachine>,
    pub endpoint: Option<PublicEndpoint>,
    pub pools: Option<PoolAccess>,
}

impl HostedDetails {
    pub(crate) fn server<H>(&self) -> Option<paths::Server<H, EnvironmentAddress>> {
        let PublicEndpoint { host, port, tls } = self.endpoint.as_ref()?;
        let ranges = self.sources.as_ref().filter(|sources| !sources.contains(&Source::EVERYONE)).and_then(|sources| {
            let others = sources.iter().filter(|source| !matches!(source, Source::Machine(_)));
            let ranges = others.map(|source| match source {
                Source::Network(range) => Some(*range),
                Source::Machine(_) | Source::Tag(_) | Source::SecurityGroup(_) | Source::Other(_) => None,
            });
            ranges.collect::<Option<BTreeSet<_>>>()
        });
        let transport = match tls {
            Tls::Disabled => Transport::Plain,
            Tls::Require => Transport::Tls(Trust::Unverified),
            Tls::PublicRoots => Transport::Tls(Trust::Public),
            Tls::Authority(certificates) => Transport::Tls(Trust::Authority(certificates.clone())),
            Tls::Server(certificates) => Transport::Tls(Trust::Server(certificates.clone())),
        };
        let ports = NEBTreeMap::new(ServiceEngine::Postgres.to_string(), Port { transport, hostname: Some(host.clone()), number: Some(*port) });
        Some(paths::Server { host: None, listeners: vec![Listener { binding: Binding::Internet { admits: ranges }, audience: Audience::Callers, ports }] })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdmittedMachine {
    pub server: Option<Identity>,
    pub sources: BTreeSet<Source>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublicEndpoint {
    pub host: Host<String>,
    pub port: NonZero<u16>,
    pub tls: Tls,
}

impl PublicEndpoint {
    pub(crate) const fn socket(&self) -> (&Host<String>, NonZero<u16>) { (&self.host, self.port) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum PoolAccess {
    Direct,
    Pooler { host: Host<String>, port: NonZero<u16> },
    Logins(BTreeMap<String, NamedPool>),
}

impl PoolAccess {
    pub(crate) fn after(self, former: Option<Self>, is_kept: impl Fn(&str) -> bool) -> Self {
        match (former, self) {
            (Some(Self::Logins(former)), Self::Logins(made)) => Self::Logins(former.into_iter().filter(|(user, _)| is_kept(user)).chain(made).collect()),
            (_, made) => made,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RestoredServer {
    pub offering: HostedService,
    pub region: Option<String>,
    pub copy: CopyOrder,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unsent: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, strum::IntoStaticStr)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[strum(serialize_all = "camelCase", const_into_str)]
pub enum ReplacementStage {
    Ordering,
    Preparing(ObjectReference),
    Moving(ObjectReference),
    Removing { replacement: Option<ObjectReference>, reason: String },
}

impl ReplacementStage {
    pub(crate) fn undo<E: Error>(self, cause: Cause<'_, E>) -> Undo<Self> {
        match (self, cause) {
            (Self::Ordering, Cause::Failed(_)) => Undo::Nothing,
            (Self::Ordering, Cause::Withdrawn(withdrawal)) => Undo::Stage(Self::Removing { replacement: None, reason: withdrawal.to_string() }),
            (Self::Preparing(replacement), Cause::Withdrawn(withdrawal)) => Undo::Stage(Self::Removing { replacement: Some(replacement), reason: withdrawal.to_string() }),
            (Self::Preparing(_), Cause::Failed(_)) | (Self::Moving(_), _) => Undo::Irreversible,
            (removing @ Self::Removing { .. }, _) => Undo::Stage(removing),
        }
    }
}

impl Staged for ReplacementStage {
    fn stage(&self) -> &'static str { self.into_str() }

    fn exclusion(&self, _: &Name) -> Option<String> { None }

    fn effect<'request>(&'request self, address: &'request Address, request: &'request Request<Infrastructure>) -> Option<Box<dyn FnOnce(&mut Snapshot) + 'request>> {
        let (Self::Moving(replacement), None) = (self, &request.outcome) else { return None };
        let (runtime, source) = (address.parent()?.child(Segment::Runtime), &RestoredServer::work(&request.work)?.copy.source);
        Some(Box::new(move |state: &mut Snapshot| {
            state.serving_mut(&runtime, source).into_iter().for_each(|serving| {
                serving.object.clone_from(replacement);
                (serving.details.endpoint, serving.details.pools) = (None, None);
            });
        }))
    }
}

impl Snapshot {
    pub(crate) fn serving_mut(&mut self, runtime: &Address, server: &ObjectReference) -> Option<&mut Supplied<HostedDetails>> {
        match self.records.get_mut(runtime).and_then(Record::outputs_mut).map(|outputs| &mut outputs.values) {
            Some(Outputs::HostedServer(serving)) if serving.object == *server => Some(serving),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Replacement {
    pub former: ObjectReference,
}

// --- [COPIES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CopiedServer {
    pub offering: HostedService,
    pub copy: CopyOrder,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, strum::IntoStaticStr)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[strum(serialize_all = "camelCase", const_into_str)]
pub enum CopyStage {
    Ordering,
    Preparing(ObjectReference),
    Sanitizing { server: ObjectReference, cutoff: Cutoff },
    Removing { server: Option<ObjectReference>, failure: Option<String> },
}

impl CopyStage {
    pub(crate) fn undo<E: Error>(self, cause: Cause<'_, E>) -> Undo<Self> {
        let failure = match cause {
            Cause::Failed(failure) => Report::new(failure).to_string(),
            Cause::Withdrawn(withdrawal) => withdrawal.to_string(),
        };
        Undo::Stage(match self {
            Self::Ordering => Self::Removing { server: None, failure: Some(failure) },
            Self::Preparing(server) | Self::Sanitizing { server, .. } => Self::Removing { server: Some(server), failure: Some(failure) },
            removing @ Self::Removing { .. } => removing,
        })
    }
}

impl Staged for CopyStage {
    fn stage(&self) -> &'static str { self.into_str() }

    fn exclusion(&self, _: &Name) -> Option<String> { None }
}

// --- [REMOVAL]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
pub struct Disposal;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DisposedServer {
    pub server: Option<RecordedName>,
}
