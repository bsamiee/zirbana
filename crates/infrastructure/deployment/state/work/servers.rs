use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use url::Host;
use uuid::Uuid;
use zirbana::app::source::ImageDigest;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::names::Name;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Id, Kind, Origin, RecordedName, Segment};
use zirbana::values::SettingValue;
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_managed_databases::copies::CopyOrder;
use zirbana_managed_databases::servers::Source;
use zirbana_placement::candidates::Assignment;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Credential, DatabaseEndpoint};
use zirbana_postgres::connection::NamedPool;
use zirbana_provisioning::procedure::{Cause, Stage, Undo};
use zirbana_provisioning::record::{Record, Request};
use zirbana_reachability::paths::{self, Binding, Transport};

use super::branches::{BranchedArchive, ServerBranch};
use super::{Infrastructure, Outputs, Rewrite, Supplied, stored};
use crate::DeploymentError;
use crate::state::Snapshot;
use crate::state::record::MemberRecord;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MACHINES]

#[stored]
pub struct Server {
    pub category: ServiceKind,
    pub on: Assignment,
    pub image: ImageDigest,
    pub major: NonZero<u16>,
    pub memory: Option<Size> = None,
    pub cpus: Option<Cpus> = None,
    pub volume: Option<Id<{ Kind::Volume }>> = None,
    pub settings: BTreeMap<String, SettingValue> = BTreeMap::new(),
    pub journal: bool = false,
    pub fronts: BTreeSet<Address> = BTreeSet::new(),
    pub holds_ports: bool = false,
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
    pub branch: Option<Box<ServerBranch>> = None,
}

#[stored]
pub struct HostedDetails {
    pub sources: Option<BTreeSet<Source>> = None,
    pub machines: BTreeMap<Id<{ Kind::Machine }>, AdmittedMachine> = BTreeMap::new(),
    pub endpoint: Option<DatabaseEndpoint> = None,
    pub pools: Option<BTreeMap<String, NamedPool>> = None,
}

impl HostedDetails {
    pub(crate) fn server<H>(&self) -> Option<paths::Server<H, EnvironmentAddress>> {
        let DatabaseEndpoint { host, port, tls, .. } = self.endpoint.as_ref()?;
        let ranges = self.sources.as_ref().filter(|sources| !sources.contains(&Source::EVERYONE)).and_then(|sources| {
            let others = sources.iter().filter(|source| !matches!(source, Source::Machine(_)));
            let ranges = others.map(|source| match source {
                Source::Network(range) => Some(*range),
                Source::Machine(_) | Source::Tag(_) | Source::SecurityGroup(_) | Source::Other(_) => None,
            });
            ranges.collect::<Option<BTreeSet<_>>>()
        });
        let endpoint = paths::Endpoint { transport: tls.clone(), host: Some(host.clone()), port: Some(*port), .. };
        Some(paths::Server::listening(None, [Binding::Internet { admits: ranges }], &BTreeMap::from([(ServiceEngine::Postgres.to_string(), endpoint)])))
    }
}

#[stored]
pub struct AdmittedMachine {
    pub server: Option<Identity> = None,
    pub sources: BTreeSet<Source> = BTreeSet::new(),
}

#[derive(Debug, Clone)]
pub struct ServedShare<'state> {
    pub server: &'state Name,
    pub machine: Option<&'state Id<{ Kind::Machine }>>,
    pub endpoint: DatabaseEndpoint,
    pub login: Credential<'state>,
    pub administrator: Option<Credential<'state>>,
}

#[stored(schemars::JsonSchema)]
#[schemars(rename = "RestoredServerOrder")]
pub struct RestoredServer {
    pub offering: HostedService,
    pub copy: CopyOrder,
    pub unsent: BTreeSet<String> = BTreeSet::new(),
}

#[stored(stage = Ordering)]
pub enum ReplacementStage {
    Ordering,
    Preparing(ObjectReference),
    Moving(ObjectReference),
    Removing { replacement: Option<ObjectReference>, reason: String },
}

impl ReplacementStage {
    pub(super) fn effect(&self, address: &Address, request: &Request<Infrastructure>) -> Option<impl FnOnce(&mut Snapshot)> {
        let (Self::Moving(replacement), true) = (self, request.is_open()) else { return None };
        let (runtime, source) = (address.parent()?.child(Segment::Runtime), &request.work_of::<RestoredServer>()?.copy.source);
        Some(move |state: &mut Snapshot| {
            state.serving_mut(&runtime, source).into_iter().for_each(|serving| {
                serving.object.clone_from(replacement);
                (serving.details.endpoint, serving.details.pools) = (None, None);
            });
        })
    }
}

impl Stage<Infrastructure> for ReplacementStage {
    fn undo(self, _: &Request<Infrastructure>, cause: Cause<'_, DeploymentError>) -> Undo<Self> {
        match (self, cause) {
            (Self::Ordering, Cause::Failed(_)) => Undo::Nothing,
            (Self::Ordering, Cause::Withdrawn(withdrawal)) => Undo::Stage(Self::Removing { replacement: None, reason: withdrawal.to_string() }),
            (Self::Preparing(replacement), Cause::Withdrawn(withdrawal)) => Undo::Stage(Self::Removing { replacement: Some(replacement), reason: withdrawal.to_string() }),
            (Self::Preparing(_), Cause::Failed(_)) | (Self::Moving(_), _) => Undo::Irreversible,
            (removing @ Self::Removing { .. }, _) => Undo::Stage(removing),
        }
    }
}

// --- [COPIES]

#[stored]
pub struct ServerCopy {
    pub server: HostedServer,
    pub copy: CopyOrder,
    pub archives: BTreeMap<Address, BranchedArchive> = BTreeMap::new(),
}

#[stored(stage)]
pub enum CopyStage {
    Ordering,
    Copying(ObjectReference),
    Removing { server: Option<ObjectReference>, failure: Option<String> },
}

impl Stage<Infrastructure> for CopyStage {
    fn undo(self, _: &Request<Infrastructure>, cause: Cause<'_, DeploymentError>) -> Undo<Self> {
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

// --- [REMOVAL]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
pub struct Disposal;

// --- [OPERATIONS] ----------------------------------------------------------------------

zirbana::Rewrite! { Infrastructure: CopyOrder, DatabaseEndpoint, NamedPool, Source }

impl MemberRecord<'_> {
    pub(crate) fn loopback(self) -> Result<DatabaseEndpoint, DeploymentError> {
        let port = self.ownership()?.engine.port().ok_or_else(|| self.missing("port of its engine"))?;
        Ok(DatabaseEndpoint { host: Host::Ipv4(Ipv4Addr::LOCALHOST), port: self.port(port)?, tls: Transport::Plain, .. })
    }
}

impl Snapshot {
    pub fn served_share(&self, share: &str) -> Option<ServedShare<'_>> {
        let (RecordedName(server), held) = self.services.instances.iter().find(|(_, held)| held.logins.contains_key(share))?;
        let hosted = self.hosted_endpoint(server).map(|endpoint| (None, endpoint.clone()));
        let (machine, endpoint) = hosted.or_else(|| {
            let writer = self.writer(server).ok()?;
            Some((writer.machine, writer.loopback().ok()?))
        })?;
        let administrator = held.administrator.as_ref().map(|login| login.current().into());
        Some(ServedShare { server, machine, endpoint, login: held.logins.get(share)?.current().into(), administrator })
    }

    pub(crate) fn hosted_endpoint(&self, server: &Name) -> Option<&DatabaseEndpoint> { self.outputs::<HostedServer>(&self.services.address(server).child(Segment::Runtime))?.details.endpoint.as_ref() }

    pub(crate) fn serving_mut(&mut self, runtime: &Address, server: &ObjectReference) -> Option<&mut Supplied<HostedDetails>> {
        match self.records.get_mut(runtime).and_then(Record::outputs_mut).map(|outputs| &mut outputs.values) {
            Some(Outputs::HostedServer(serving)) if serving.object == *server => Some(serving),
            _ => None,
        }
    }

    pub(crate) fn unfinished_copies(&self) -> impl Iterator<Item = Address> {
        self.all_records().filter(|(_, record)| record.open().is_some_and(|open| open.work_of::<ServerCopy>().is_some())).map(|(address, _)| address)
    }

    pub(crate) fn archive_branches(&self) -> impl Iterator<Item = ArchiveBranch<'_>> {
        self.works::<ServerCopy>().filter_map(|(address, copy)| Some(ArchiveBranch { address, request: self.current(address)?.id, copy, object: self.object(address)? }))
    }

    pub(crate) fn forget_ended(&mut self, address: &Address) {
        let is_kept = self.object(address).is_some() || self.record(address).is_some_and(|record| record.open().is_some() || !record.abandoned.is_empty());
        if let (false, Entry::Occupied(ended)) = (is_kept, self.entry(address)) {
            ended.remove();
        }
    }
}
