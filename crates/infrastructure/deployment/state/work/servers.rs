use core::error::Error;
use core::num::NonZero;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEBTreeMap;
use serde::{Deserialize, Serialize};
use url::Host;
use uuid::Uuid;
use zirbana::app::source::ImageDigest;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Id, Kind, Origin, RecordedName, Segment};
use zirbana::values::SettingValue;
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_managed_databases::copies::CopyOrder;
use zirbana_managed_databases::servers::Source;
use zirbana_placement::candidates::Assignment;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::connection::{NamedPool, Tls};
use zirbana_provisioning::procedure::{Cause, Undo};
use zirbana_provisioning::record::{Record, Request};
use zirbana_reachability::paths::{self, Binding, Listener, Port, Transport, Trust};

use super::branches::{BranchedArchive, ServerBranch};
use super::continuity::{RecoveryStage, RestorePhase};
use super::{Infrastructure, Outputs, Rewrite, Supplied, stored};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MACHINES]

#[stored]
pub struct Server {
    pub category: ServiceKind,
    pub on: Assignment,
    pub image: ImageDigest,
    pub major: Option<NonZero<u16>> = None,
    pub memory: Option<Size> = None,
    pub cpus: Option<Cpus> = None,
    pub volume: Option<Id<{ Kind::Volume }>> = None,
    pub settings: BTreeMap<String, SettingValue> = BTreeMap::new(),
    pub journal: bool = false,
    pub fronts: BTreeSet<Address> = BTreeSet::new(),
}

// --- [SUPPLIERS]

#[stored(schemars::JsonSchema)]
pub struct HostedServer {
    pub instance: RecordedName,
    pub resource: String,
    pub provider: HostedService,
    pub major: NonZero<u16>,
    pub consumers: BTreeSet<ComputeTarget>,
    pub origin: Origin,
    pub branch: Option<ServerBranch> = None,
}

#[stored]
pub struct HostedDetails {
    pub sources: Option<BTreeSet<Source>> = None,
    pub machines: BTreeMap<Id<{ Kind::Machine }>, AdmittedMachine> = BTreeMap::new(),
    pub endpoint: Option<PublicEndpoint> = None,
    pub pools: Option<PoolAccess> = None,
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
        Some(paths::Server { host: None, listeners: vec![Listener { binding: Binding::Internet { admits: ranges }, ports }] })
    }
}

#[stored]
pub struct AdmittedMachine {
    pub server: Option<Identity> = None,
    pub sources: BTreeSet<Source> = BTreeSet::new(),
}

#[stored]
pub struct PublicEndpoint {
    pub host: Host<String>,
    pub port: NonZero<u16>,
    pub tls: Tls,
}

impl PublicEndpoint {
    pub(crate) const fn socket(&self) -> (&Host<String>, NonZero<u16>) { (&self.host, self.port) }
}

#[stored]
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

#[stored(schemars::JsonSchema)]
#[schemars(rename = "RestoredServerOrder")]
pub struct RestoredServer {
    pub offering: HostedService,
    pub region: Option<String>,
    pub copy: CopyOrder,
    pub unsent: BTreeSet<String> = BTreeSet::new(),
}

#[stored(stage)]
pub enum ReplacementStage {
    Ordering,
    Preparing(ObjectReference),
    Moving(ObjectReference),
    Removing { replacement: Option<ObjectReference>, reason: String },
}

impl RecoveryStage for ReplacementStage {
    const FIRST: Self = Self::Ordering;

    fn phase(&self) -> RestorePhase { RestorePhase { finishes_alone: matches!(self, Self::Moving(_) | Self::Removing { .. }), .. } }

    fn undo<E: Error>(self, cause: Cause<'_, E>) -> Undo<Self> {
        match (self, cause) {
            (Self::Ordering, Cause::Failed(_)) => Undo::Nothing,
            (Self::Ordering, Cause::Withdrawn(withdrawal)) => Undo::Stage(Self::Removing { replacement: None, reason: withdrawal.to_string() }),
            (Self::Preparing(replacement), Cause::Withdrawn(withdrawal)) => Undo::Stage(Self::Removing { replacement: Some(replacement), reason: withdrawal.to_string() }),
            (Self::Preparing(_), Cause::Failed(_)) | (Self::Moving(_), _) => Undo::Irreversible,
            (removing @ Self::Removing { .. }, _) => Undo::Stage(removing),
        }
    }
}

impl ReplacementStage {
    pub(super) fn effect(&self, address: &Address, request: &Request<Infrastructure>) -> Option<impl FnOnce(&mut Snapshot)> {
        let (Self::Moving(replacement), None) = (self, &request.outcome) else { return None };
        let (runtime, source) = (address.parent()?.child(Segment::Runtime), &request.work_of::<RestoredServer>()?.copy.source);
        Some(move |state: &mut Snapshot| {
            state.serving_mut(&runtime, source).into_iter().for_each(|serving| {
                serving.object.clone_from(replacement);
                (serving.details.endpoint, serving.details.pools) = (None, None);
            });
        })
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

#[stored]
pub struct Replacement {
    pub former: ObjectReference,
}

// --- [COPIES]

#[stored]
pub struct ServerCopy {
    pub resource: String,
    pub instance: RecordedName,
    pub offering: HostedService,
    pub major: NonZero<u16>,
    pub copy: CopyOrder,
    pub archives: BTreeMap<Address, BranchedArchive> = BTreeMap::new(),
}

#[stored(stage)]
pub enum CopyStage {
    Ordering,
    Copying(ObjectReference),
    Removing { server: Option<ObjectReference>, failure: Option<String> },
}

impl CopyStage {
    pub(crate) fn undo<E: Error>(self, cause: Cause<'_, E>) -> Undo<Self> {
        let server = match self {
            Self::Ordering => None,
            Self::Copying(server) => Some(server),
            removing @ Self::Removing { .. } => return Undo::Stage(removing),
        };
        Undo::Stage(Self::Removing { server, failure: Some(cause.to_string()) })
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ArchiveBranch<'state> {
    pub address: &'state Address,
    pub request: Uuid,
    pub copy: &'state ServerCopy,
    pub object: &'state ObjectReference,
}

impl Snapshot {
    pub(crate) fn unfinished_copies(&self) -> impl Iterator<Item = Address> {
        self.all_records().filter(|(_, record)| record.open().is_some_and(|open| open.work_of::<ServerCopy>().is_some())).map(|(address, _)| address)
    }

    pub(crate) fn archive_branches(&self) -> impl Iterator<Item = ArchiveBranch<'_>> {
        self.works::<ServerCopy>().filter_map(|(address, copy)| Some(ArchiveBranch { address, request: self.record(address)?.current.as_ref()?.id, copy, object: self.object(address)? }))
    }

    pub(crate) fn forget_ended(&mut self, address: &Address) {
        let is_kept = self.object(address).is_some() || self.record(address).is_some_and(|record| record.open().is_some() || !record.abandoned.is_empty());
        if let (false, Entry::Occupied(ended)) = (is_kept, self.entry(address)) {
            ended.remove();
        }
    }
}

// --- [REMOVAL]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
pub struct Disposal;

zirbana::Rewrite! { Infrastructure: CopyOrder, NamedPool, Source, Tls }
