use core::{borrow::Borrow, convert::identity, fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, sync::Arc};

use bytesize::ByteSize;
use futures::future::OptionFuture;
use itertools::{Either, Itertools, chain};
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use oci_spec::image::{Arch, Os, Platform};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use tokio::time::Instant;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject, grouped};
use zirbana::hosting::HostedService;
use zirbana::machine::{self, assets::Asset};
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Origin, Segment, ZoneId};
use zirbana_accounts::{Lookup, Observation, ProviderError, SyncStatus, quotas::Quota};
use zirbana_compute::{machines, offers::Offering};
use zirbana_costs::prices::Estimate;
use zirbana_dns::zones::Zone;
use zirbana_docker::Project;
use zirbana_edge::Tunnel;
use zirbana_machine::facts::network;
use zirbana_managed_databases::offers;
use zirbana_object_storage::buckets::Bucket;
use zirbana_placement::candidates::Located;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::{ServicePlacement, Share, ShareKind};
use zirbana_provisioning::desired::ObservedState;
use zirbana_registry::platforms;

use self::holdings::Surveying;
use crate::accounts::compute::terms;
use crate::accounts::requirements::Missing;
use crate::accounts::{AccountError, AssetDetails};
use crate::changes::observation::ResourceObservation;
use crate::clusters::namespaces;
use crate::errors::{ErrorReport, refused, unsupported_by};
use crate::host::each;
use crate::machines::configuration::{HostReview, HostSettings};
use crate::machines::filesystems::hosted::Observed;
use crate::machines::hosts::{Facts, GpuWorkloads, Provision, Reached};
use crate::machines::servers::{self, Access};
use crate::machines::storage;
use crate::network::connectivity::Connectivity;
use crate::network::connectivity::callers::CallerPath;
use crate::network::connectivity::hosts::{Reported, Reports};
use crate::network::ingress::{declares, dns, edge};
use crate::network::meshes::DeclaredMesh;
use crate::network::observation::{Network, write_internet_routes};
use crate::plan::notes::Note;
use crate::plan::{Desired, Draft, Planner};
use crate::retirement::selection::undeclared;
use crate::retirement::services::holds_data;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::{bucket_spec, hosted, object_storage};
use crate::state::Snapshot;
use crate::state::copies::CopiedResource;
use crate::state::work::machines::Runtime;
use crate::state::work::meshes::MeshHost;
use crate::state::work::routes::Exposure;
use crate::state::work::steps::StepKind;
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod demand;
mod filesystems;
pub mod holdings;
pub mod rollout;
mod supervision;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [INVENTORY]

#[serde_as]
#[derive(Debug, Default, Serialize, schemars::JsonSchema)]
pub struct Inventory {
    pub machines: BTreeMap<Name, Machine>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub assets: BTreeMap<Address, Option<Observation<AssetDetails>>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub offers: BTreeMap<Address, Offer>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) managed: BTreeMap<Name, hosted::Change>,
    pub buckets: Vec<BucketEvidence>,
    #[serde_as(as = "Vec<DisplayFromStr>")]
    #[schemars(with = "Vec<String>")]
    pub missing: Vec<Missing>,
    #[serde(rename = "declaredNetworks")]
    pub networks: Vec<Vpc>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub connectivity: BTreeMap<Name, Network>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub exposures: BTreeMap<Id<{ Kind::Machine }>, Exposure>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<CallerPath>,
    #[schemars(with = "BTreeMap<String, Vec<String>>")]
    pub platforms: BTreeMap<String, Vec<Arch>>,
    pub zones: Vec<Observation<Zone>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub holdings: Vec<holdings::Holdings>,
    pub overlay: Option<String>,
    #[serde_as(as = "Option<ErrorReport>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub unscheduled: Option<DeploymentError>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub copies: BTreeMap<Address, CopiedResource>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
    #[serde_as(as = "Vec<ErrorReport>")]
    #[schemars(with = "Vec<String>")]
    pub failures: Vec<DeploymentError>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub renamed: BTreeMap<Address, Address>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub undeclared: BTreeMap<Address, Stays>,

    // --- [READINGS]
    #[serde(skip)]
    pub(crate) observations: BTreeMap<Address, ResourceObservation>,
    #[serde(skip)]
    pub(crate) hosted: BTreeMap<Address, Observed>,
    #[serde(skip)]
    pub(crate) contents: BTreeMap<Address, namespaces::Contents>,
    #[serde(skip)]
    pub(crate) mesh: Option<DeclaredMesh>,
    #[serde(skip)]
    pub(crate) tunnels: BTreeMap<Address, Option<Observation<Tunnel>>>,
    #[serde(skip)]
    pub(crate) leaving: BTreeMap<Address, Name>,
    #[serde(skip)]
    pub(crate) exchange: Arc<MessageExchange>,
    #[serde(skip)]
    pub(crate) units: BTreeMap<Name, zirbana_service_manager::Observation>,
    #[serde(skip)]
    unsupported_ttls: BTreeMap<ZoneId, String>,
    #[serde(skip)]
    outside: BTreeSet<Name>,
    #[serde(skip)]
    excluded: BTreeMap<Name, Vec<Name>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Stays {
    #[display(" until `destroy` removes it")]
    Undeclared,
    #[display(" with its data until `destroy --delete` names it")]
    Data,
    #[display(" and runs until it has the messages sent to it. The next complete `apply` after that stops it")]
    Awaited,
    #[display(", as {_0} is protected")]
    Protected(Address),
    #[display(", as {object} is in use by {}", users.iter().format(" and "))]
    Lent { object: Address, users: BTreeSet<EnvironmentAddress> },
    #[display(" as it is, and the next complete `apply` forgets it")]
    Read,
    #[display(" as it is until `destroy` empties it")]
    Former,
}

impl Stays {
    fn of(state: &Snapshot, users: &BTreeMap<Address, BTreeSet<EnvironmentAddress>>, address: &Address) -> Self {
        Self::lent(users, address).unwrap_or_else(|| match state.protection(address) {
            _ if state.is_borrowed(address) => Self::Read,
            Some(protected) => Self::Protected(protected.clone()),
            None if holds_data(state, address) => Self::Data,
            None if state.is_unanswered(address) => Self::Read,
            None => Self::Undeclared,
        })
    }

    fn lent(users: &BTreeMap<Address, BTreeSet<EnvironmentAddress>>, address: &Address) -> Option<Self> {
        let (object, users) = users.iter().find(|(object, _)| address.contains(object))?;
        Some(Self::Lent { object: object.clone(), users: users.clone() })
    }
}

#[derive(Debug, Serialize, derive_more::Display, schemars::JsonSchema)]
#[display("bucket {name} in {offering} {standing}: {bucket}")]
pub struct BucketEvidence {
    #[serde(skip)]
    pub owner: Address,
    pub offering: HostedService,
    pub name: String,
    pub standing: SyncStatus,
    #[serde(flatten)]
    pub bucket: Bucket,
}

// --- [OFFERS]

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[schemars(rename = "ResourceOffer")]
pub struct Offer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<Estimate> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quotas: Option<Vec<Quota>> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<offers::Offer> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unread: Option<String> = None,
}

impl Offer {
    pub fn estimate(&self) -> Option<&Estimate> { self.price.as_ref().or_else(|| Some(&self.database.as_ref()?.estimate)) }

    fn and(self, other: Self) -> Self {
        Self { price: self.price.or(other.price), quotas: self.quotas.or(other.quotas), database: self.database.or(other.database), unread: self.unread.or(other.unread) }
    }

    fn facts(&self) -> impl Iterator<Item = String> {
        let Self { price, quotas, database, unread } = self;
        let unread = unread.iter().map(|reason| format!("offer unavailable ({reason})"));
        chain!(price.iter().map(ToString::to_string), database.iter().map(ToString::to_string), quotas.iter().flatten().map(ToString::to_string), unread)
    }

    fn obstacles(&self) -> impl Iterator<Item = (FailureClass, String)> {
        let restricted = self.database.iter().filter(|offer| !offer.restrictions.is_empty());
        let restricted = restricted.map(|offer| (FailureClass::Refused, offer.restrictions.iter().join(", ")));
        restricted.chain(self.unread.iter().map(|reason| (FailureClass::Unavailable, reason.clone())))
    }
}

// --- [FINDINGS]

#[derive(Debug, Default)]
pub(crate) struct Findings {
    pub(crate) observations: Vec<(Address, ResourceObservation)>,
    offers: Vec<(Address, Offer)>,
    notes: Vec<Note>,
    pub(crate) failures: Vec<DeploymentError>,
}

impl Findings {
    fn observes(&self, address: &Address) -> bool { self.observations.iter().any(|(observed, _)| observed == address) }

    pub(crate) fn settle<T>(&mut self, subject: impl Into<Subject>, reading: Result<T, impl Into<DeploymentError>>) -> Option<T> {
        reading.map_err(|source| self.failures.push(source.into().at(subject))).ok()
    }

    pub(crate) fn read<T: Into<Self>>(parts: impl IntoIterator<Item = T>) -> Self {
        let mut findings = parts.into_iter().collect::<Self>();
        let unread = findings.observations.iter().filter_map(|(address, ResourceObservation { state, class, .. })| {
            let ObservedState::Unread(reason) = state else { return None };
            Some(DeploymentError::reported(*class, reason.as_str()).at(address.clone()))
        });
        findings.failures.extend(unread.collect_vec());
        findings
    }

    fn lost(address: Address, reason: String) -> Self { Self::read([(address, ResourceObservation::lost(ObservedState::Unread(reason)))]) }

    fn offered(order: &Address, price: Option<Estimate>, quotas: Option<Vec<Result<Quota, ProviderError>>>) -> Self {
        let (quotas, unread): (Option<Vec<_>>, Option<Vec<_>>) = quotas.map(|quotas| quotas.into_iter().partition_result()).unzip();
        let mut findings = unread.iter().flatten().map(|error| Note::UnreadQuota { order: order.clone(), reason: Report::new(error).to_string() }).collect::<Self>();
        findings.extend((price.is_some() || quotas.is_some()).then(|| (order.clone(), Offer { price, quotas, .. })));
        findings
    }

    pub(super) fn gathered<Answer, Answers: Default + Extend<Answer>>(read: impl IntoIterator<Item = (impl IntoIterator<Item = Answer>, Self)>) -> (Answers, Self) {
        let mut answers = Answers::default();
        let findings = read.into_iter().map(|(answer, findings)| {
            answers.extend(answer);
            findings
        });
        let findings = findings.collect();
        (answers, findings)
    }
}

impl From<Note> for Findings {
    fn from(note: Note) -> Self { Self { notes: vec![note], ..Self::default() } }
}

impl From<DeploymentError> for Findings {
    fn from(failure: DeploymentError) -> Self { Self { failures: vec![failure], ..Self::default() } }
}

impl From<(Address, DeploymentError)> for Findings {
    fn from((address, failure): (Address, DeploymentError)) -> Self { failure.at(address).into() }
}

impl From<(Address, Offer)> for Findings {
    fn from(offer: (Address, Offer)) -> Self { Self { offers: vec![offer], ..Self::default() } }
}

impl From<(Address, ResourceObservation)> for Findings {
    fn from(observation: (Address, ResourceObservation)) -> Self { Self { observations: vec![observation], ..Self::default() } }
}

impl From<(Address, Result<ResourceObservation, DeploymentError>)> for Findings {
    fn from((address, reading): (Address, Result<ResourceObservation, DeploymentError>)) -> Self {
        match reading {
            Ok(observation) => (address, observation).into(),
            Err(failure) => (address, failure).into(),
        }
    }
}

impl<T: Into<Self>> Extend<T> for Findings {
    fn extend<Subjects: IntoIterator<Item = T>>(&mut self, subjects: Subjects) {
        for Self { observations, offers, notes, failures } in subjects.into_iter().map(Into::into) {
            self.observations.extend(observations);
            self.offers.extend(offers);
            self.notes.extend(notes);
            self.failures.extend(failures);
        }
    }
}

impl<T: Into<Self>> FromIterator<T> for Findings {
    fn from_iter<Subjects: IntoIterator<Item = T>>(subjects: Subjects) -> Self {
        let mut findings = Self::default();
        findings.extend(subjects);
        findings
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unresolved {
    pub at: Option<Site>,
    pub class: FailureClass,
    pub reason: String,
}

impl From<&Refusal> for Unresolved {
    fn from(Refusal { at, reason, .. }: &Refusal) -> Self { Self { at: Some(at.clone()), class: FailureClass::Refused, reason: reason.to_string() } }
}

impl Unresolved {
    pub(crate) fn of(failure: &DeploymentError) -> Vec<Self> {
        let whole = |at: Option<Site>| Self { at, class: failure.class(), reason: Report::new(failure).to_string() };
        match failure {
            DeploymentError::Failed(failures) => failures.iter().flat_map(Self::of).collect(),
            DeploymentError::Refused { refusals, .. } => refusals.iter().map(Self::from).collect(),
            DeploymentError::Shared(source) => Self::of(source),
            DeploymentError::Within(scoped) => Self::of(&scoped.source),
            DeploymentError::During { source, .. } | DeploymentError::Cleanup { failure: source, .. } => Self::of(source).into_iter().map(|cause| cause.at).unique().map(whole).collect(),
            DeploymentError::At { subject, source } => vec![Self { reason: Report::new(source.as_ref()).to_string(), ..whole(Some(subject.clone().into())) }],
            DeploymentError::Resource { address, reason } => vec![Self { reason: reason.clone(), ..whole(Some(Address::clone(address).into())) }],
            DeploymentError::Change(error) => vec![whole(Some(error.address.clone().into()))],
            DeploymentError::Foreign(_)
            | DeploymentError::Undeclared(_)
            | DeploymentError::Ended { .. }
            | DeploymentError::Regroup
            | DeploymentError::Unplanned { .. }
            | DeploymentError::Destination { .. }
            | DeploymentError::Unsupported { .. }
            | DeploymentError::Reported { .. }
            | DeploymentError::Recorded(_)
            | DeploymentError::Unresolved(_)
            | DeploymentError::Unsupplied(_)
            | DeploymentError::Stale { .. }
            | DeploymentError::Store(_)
            | DeploymentError::Ssh(_)
            | DeploymentError::Provider(_)
            | DeploymentError::Postgres(_) => vec![whole(None)],
        }
    }

    fn subject(&self) -> Option<&Subject> { self.at.as_ref().map(|at| &at.subject) }

    pub fn address(&self) -> Option<&Address> {
        match self.subject()? {
            Subject::Declared(address) if !matches!(address.root(), Segment::Environment(_)) => Some(address),
            Subject::Declared(_) | Subject::Backend | Subject::Local => None,
        }
    }

    fn repeats(&self, known: &Self) -> bool { self.reason == known.reason && known.subject().zip(self.subject()).map_or_else(|| known.at == self.at, |(known, subject)| covers(known, subject)) }
}

impl fmt::Display for Unresolved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.at.iter().try_for_each(|at| write!(f, "{at}: "))?;
        f.write_str(&self.reason)
    }
}

// --- [MACHINES]

#[serde_as]
#[derive(Debug, Default, Serialize, schemars::JsonSchema)]
pub struct Machine {
    pub capacity: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested: Option<Demand>,
    pub observed: Option<Offering>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<Observation<machines::Machine>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provision: Option<Provision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<Facts>,
    #[serde(skip)]
    pub(crate) settings: Option<HostSettings>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<Name, rollout::Service>,
}

impl Machine {
    fn accessed(self, declared: &machine::Machine, seen: Result<Access<Seen>, DeploymentError>, restarts: bool, state: &Snapshot) -> ((Self, Option<Reached>), Findings) {
        let (address, mut findings) = (Address::from(&declared.id), Findings::default());
        let is_absent = |error: &&DeploymentError| matches!(error, DeploymentError::Provider(error) if error.refusal() == Some(zirbana_accounts::Refusal::Absent));
        let loss = seen.as_ref().err().filter(is_absent).filter(|_| state.work(&address).is_some());
        findings.extend(loss.map(|error| (address.clone(), ResourceObservation::lost(ObservedState::Unread(Report::new(error).to_string())))));
        let Some(Access { instance: server, connection, provision }) = findings.settle(address.clone(), seen) else { return ((self, None), findings) };
        let provision = provision.map(|provision| provision.or(restarts.then_some(Provision::Start)));
        let reviewed = provision.as_ref().copied().map_err(|error| Unresolved::of(error).into_iter().map(|cause| cause.reason).join("; "));
        findings.extend(server.as_ref().map(|server| (address.clone(), servers::observation(declared, server, reviewed, state))));
        let provision = findings.settle(address.clone(), provision).flatten();
        let machine = Self { server, provision, ..self };
        let (machine, reached) = match findings.settle(address.clone(), connection).flatten() {
            Some(Seen { host, settings, reached }) => (Self { host: Some(host), settings, ..machine }, Some(reached)),
            None => (machine, None),
        };
        findings.extend(machine.empties_temporary_disk().then_some(Note::EmptiedDisk { machine: address }));
        ((machine, reached), findings)
    }

    fn empties_temporary_disk(&self) -> bool {
        let is_stopped = matches!(self.provision, Some(Provision::Resize | Provision::Start));
        is_stopped
            && self.server.as_ref().is_some_and(|server| {
                server.observed.lifecycle == machines::Lifecycle::Persistent { local: machines::LocalStorage::Temporary } && server.observed.power == machines::PowerState::Running
            })
    }
}

impl fmt::Display for Machine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { capacity, requested, observed, server, provision, host, services, .. } = self;
        write!(f, "{capacity}")?;
        observed.iter().try_for_each(|offering| write!(f, ", {offering}"))?;
        server.iter().try_for_each(|server| write!(f, ", server {}, {}", server.identity.id, server.observed))?;
        provision.iter().try_for_each(|provision| write!(f, ", {provision}"))?;
        host.iter().try_for_each(|host| write!(f, ", {host}"))?;
        requested.iter().try_for_each(|requested| write!(f, "\n  carries {requested}"))?;
        services.iter().try_for_each(|(instance, change)| write!(f, "\n  service {instance} {change}"))
    }
}

struct Seen {
    host: Facts,
    settings: Option<HostSettings>,
    reached: Reached,
}

#[derive(Debug, Default, Clone, Copy, Serialize, derive_more::Add, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Demand {
    pub replicas: u128,
    pub containers: u128,
    pub services: u128,
    pub daemons: u128,
    #[serde(with = "rust_decimal::serde::float")]
    #[schemars(with = "f64")]
    pub cpus: Decimal,
    pub memory_bytes: u128,
    pub gpus: u128,
    pub unspecified_cpu: u128,
    pub unspecified_memory: u128,
}

impl fmt::Display for Demand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { replicas, containers, services, daemons, cpus, memory_bytes, gpus, unspecified_cpu, unspecified_memory } = *self;
        let stated = |count: u128, what: &str| (count > 0).then(|| format!("{count} {what}"));
        let held = [
            stated(replicas, "process replicas"),
            stated(containers, "containers"),
            stated(services, "services"),
            stated(daemons, "daemons"),
            (cpus > Decimal::ZERO).then(|| format!("{cpus} CPUs")),
            (memory_bytes > 0).then(|| format!("{} memory", ByteSize(u64::try_from(memory_bytes).unwrap_or(u64::MAX)))),
            stated(gpus, "GPUs"),
            stated(unspecified_cpu, "without a CPU limit"),
            stated(unspecified_memory, "without a memory limit"),
        ];
        let held = held.into_iter().flatten().join(", ");
        f.write_str(if held.is_empty() { "nothing" } else { &held })
    }
}

impl fmt::Display for Inventory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.machines.iter().filter(|(name, _)| !self.outside.contains(*name)).try_for_each(|(name, machine)| writeln!(f, "machine {name}: {machine}"))?;
        self.assets.iter().try_for_each(|(asset, found)| match found {
            Some(Observation { identity, condition, .. }) => writeln!(f, "{asset} at {} is {condition}", identity.id),
            None => writeln!(f, "{asset} is absent"),
        })?;
        self.offers.iter().try_for_each(|(address, offer)| offer.facts().try_for_each(|fact| writeln!(f, "{address}: {fact}")))?;
        self.buckets.iter().try_for_each(|bucket| writeln!(f, "{bucket}"))?;
        self.platforms.iter().try_for_each(|(image, arches)| writeln!(f, "{image} runs on Linux {}", arches.iter().format(", ")))?;
        self.networks.iter().try_for_each(|network| {
            writeln!(f, "declared network {}: {}", network.id.name(), network.blocks.iter().format(", "))?;
            network.subnets.iter().try_for_each(|subnet| {
                writeln!(f, "  {}: {}", subnet.cidr, subnet.members().format(", "))?;
                subnet.routes.iter().try_for_each(|route| writeln!(f, "    {} via {}", route.to, route.via))
            })?;
            let observed = self.connectivity.get(network.id.name());
            write_internet_routes(f, network, observed)?;
            let Some(observed) = observed else { return Ok(()) };
            observed.changes.iter().try_for_each(|(key, action)| writeln!(f, "  {action} {key}"))?;
            let mut guarded = observed.guarded.iter();
            guarded.try_for_each(|(name, groups)| writeln!(f, "  {name} answers what {} admits, as the firewall of this network does not reach it", groups.iter().format(", ")))?;
            observed.internet_access.iter().try_for_each(|access| write!(f, "network {}: {access}", network.id.name()))
        })?;
        self.exposures.iter().try_for_each(|(entrance, exposure)| writeln!(f, "routes enter at {entrance}, {exposure}"))?;
        self.zones.iter().try_for_each(|zone| writeln!(f, "zone {}", zone.observed))?;
        self.holdings.iter().try_for_each(|held| write!(f, "{held}"))?;
        self.overlay.iter().try_for_each(|overlay| writeln!(f, "access: {overlay}"))?;
        self.copies.iter().try_for_each(|(owner, CopiedResource { source, captured, .. })| writeln!(f, "{owner} starts from {source}, captured {captured}"))?;
        self.renamed.iter().try_for_each(|(former, current)| writeln!(f, "rename {former} to {current}, with everything recorded below it"))?;
        self.undeclared.iter().try_for_each(|(target, stays)| writeln!(f, "undeclared: {target} stays{stays}"))
    }
}

impl From<Findings> for Inventory {
    fn from(findings: Findings) -> Self {
        let mut inventory = Self::default();
        inventory.record(findings);
        inventory
    }
}

impl<'run> From<&'run Inventory> for Reports<'run> {
    fn from(Inventory { machines, connectivity, mesh, .. }: &'run Inventory) -> Self {
        let starting = machines.iter().filter(|(_, machine)| machine.starts()).map(|(name, _)| name).collect();
        let machines = machines.iter().map(|(name, machine)| (name, Reported { facts: machine.host.as_ref(), server: machine.server.as_ref() }));
        Self { machines: machines.collect(), starting, networks: connectivity, mesh: mesh.as_ref(), .. }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DESIRED_STATE]

impl Planner<'_> {
    fn priced(&self) -> Option<Timestamp> { (!self.review.restores() && !self.review.is_drift()).then(Timestamp::now) }
}

impl<'project> Desired<'project> {
    pub(super) async fn survey(&self, state: Option<&Snapshot>) -> (Inventory, BTreeMap<Name, Reached>, BTreeMap<Name, Option<NonZero<u16>>>) {
        let (environment, unrecorded) = (self.environment, Snapshot::default());
        let topology = self.topology(state.unwrap_or(&unrecorded), environment.public_ingress(&self.intent.routes));
        let instances = &self.intent.resources.instances;
        let selected = |address: &Address| self.concerns(&address.clone().into());
        let looking = state.map(|state| {
            let hosts = environment.hosts().filter(move |machine| !state.is_down(machine.id.name()));
            let served = instances.iter().filter(|instance| hosted::managed(instance).is_none() || selected(&instance.address()));
            let databases = instances.iter().filter_map(|instance| Some((instance.address(), hosted::managed(instance)?))).collect();
            let surveying = Surveying { operator: self, state, databases, .. };
            Box::pin(async move {
                tokio::join!(
                    Box::pin(each(hosts, self.run.parallel, async |machine| (machine, Box::pin(self.observe_machine(machine, state)).await))),
                    each(served, self.run.parallel, async |instance| (instance, self.postgres_major(instance, state).await)),
                    self.observe_assets(state),
                    self.observe_shared_filesystems(state, selected, self.priced()),
                    self.tunnels(state),
                    self.clusters(state),
                    surveying.read(selected),
                )
            })
        });
        let ((machines, offered), disks, (zones, unsupported_ttls, compared), (buckets, hosted), networks, recorded) =
            tokio::join!(self.machine_offers(), self.disk_prices(), self.zones(state), self.hosted_services(state), topology.observe(), OptionFuture::from(looking),);
        let mut inventory = Inventory {
            machines,
            buckets,
            missing: self.missing.clone(),
            networks: environment.networks.clone(),
            zones,
            overlay: self.mesh().map(ToString::to_string),
            unsupported_ttls,
            ..Inventory::default()
        };
        [offered, disks, compared, hosted].into_iter().for_each(|findings| inventory.record(findings));
        let networks = inventory.settle(&environment.id, networks).unwrap_or_default();
        inventory.connectivity = networks.into_iter().filter_map(|(name, network)| Some((name.clone(), inventory.settle(Segment::Network(name), network)?))).collect();
        let Some((state, recorded)) = state.zip(recorded) else { return (inventory, BTreeMap::new(), BTreeMap::new()) };
        let (hosts, majors, assets, filesystems, (tunnels, tunnelled), (clusters, answered), (holdings, conflicts)) = recorded;

        // --- [MACHINES]

        let ((assets, restarts), findings) = self.assets(assets, &hosts, state).await;
        inventory.assets = assets;
        inventory.record(findings);
        let mut machines = BTreeMap::new();
        for (declared, seen) in hosts {
            let name = declared.id.name();
            let ((machine, reached), findings) = inventory.machines.remove(name).unwrap_or_default().accessed(declared, seen, restarts.contains(&Some(name.clone())), state);
            inventory.machines.insert(name.clone(), machine);
            machines.extend(reached.map(|reached| (name.clone(), reached)));
            inventory.record(findings);
        }
        let (excluded, shut_out) = inventory.operator_access(environment, self.is_whole());
        inventory.excluded = excluded;

        // --- [SERVICES]

        let majors = majors.into_iter().map(|(instance, major)| {
            let (address, offer) = (instance.address(), inventory.offers.get(&instance.address()));
            let major = major.and_then(|major| match major.or_else(|| offer?.database.as_ref()?.default_major()) {
                None if hosted::managed(instance).is_some() && offer.is_none_or(|offer| offer.unread.is_none()) =>
                    Err(unsupported_by(instance.name(), "the provider listed no available PostgreSQL major")),
                major => Ok(major),
            });
            (instance.name().clone(), inventory.settle(address, major).flatten())
        });
        let majors = majors.collect();
        let login = |name: &Name| machines.get(name).map(|reached: &Reached| &reached.connection);
        let (guests, routes, (mesh, joined)) =
            tokio::join!(self.guest_disks(&inventory, &machines, state), topology.observations(&inventory.connectivity, login), self.declared_peers(&inventory, &machines, state));
        let (filesystems, reviewed) = Findings::gathered(filesystems.into_iter().map(|(address, reviewed)| Findings::of_filesystem(address, reviewed)));
        let findings = [shut_out, guests, routes.into_iter().collect(), joined, reviewed, tunnelled, answered, conflicts.into_iter().collect()];
        findings.into_iter().for_each(|findings| inventory.record(findings));
        (Inventory { holdings, hosted: filesystems, contents: clusters, mesh, tunnels, ..inventory }, machines, majors)
    }

    // --- [OFFERS]

    fn offered(&self, address: Address, answer: Result<Option<Offer>, impl Borrow<AccountError>>) -> Option<(Address, Offer)> {
        let offer = match answer {
            Ok(offer) => offer,
            Err(error) => {
                let error: &AccountError = error.borrow();
                (!is_explained(&self.missing, &address.clone().into(), error)).then(|| Offer { unread: Some(Report::new(error).to_string()), .. })
            }
        };
        Some((address, offer?))
    }

    async fn machine_offers(&self) -> (BTreeMap<Name, Machine>, Findings) {
        let (environment, at) = (self.environment, Timestamp::now());
        let is_offered = |machine: &&machine::Machine| !matches!(machine.origin, Origin::Existing(_));
        let orders = environment.machines.iter().filter(is_offered).map(|machine| (terms(machine, environment), machine)).collect::<BTreeMap<_, _>>();
        let offerings = each(orders, self.run.parallel, async |(terms, machine)| (terms, self.accounts.offering(machine, environment, at).await)).await;
        let offerings = offerings.into_iter().collect::<BTreeMap<_, _>>();
        let machines = environment.machines.iter().map(|machine| {
            let answer = Some(machine).filter(is_offered).and_then(|machine| offerings.get(&terms(machine, environment)));
            let unread = answer.and_then(|answer| self.offered((&machine.id).into(), answer.as_ref().map(|_| None)));
            let observed = answer.and_then(|answer| answer.as_ref().ok()?.clone());
            ((machine.id.name().clone(), Machine { capacity: machine.capacity.to_string(), observed, ..Machine::default() }), unread.into_iter().collect::<Findings>())
        });
        machines.unzip()
    }

    async fn disk_prices(&self) -> Findings {
        let disks = self.priced().into_iter().flat_map(|at| self.environment.disks.iter().map(move |disk| (disk, at)));
        let prices = each(disks, self.run.parallel, async |(disk, at)| (Address::from(&disk.id), self.accounts.asset_price(Asset::Disk(disk), self.environment, at).await));
        prices.await.into_iter().filter_map(|(address, price)| self.offered(address, price.map(|price| price.map(|price| Offer { price: Some(price), .. })))).collect()
    }

    async fn hosted_services(&self, state: Option<&Snapshot>) -> (Vec<BucketEvidence>, Findings) {
        let at = Timestamp::now();
        let hosted = self.intent.resources.instances.iter().filter_map(|instance| Some((instance, instance.hosting.provider()?)));
        let hosted = hosted.filter(|(instance, _)| self.concerns(&instance.address().into()));
        let read = each(hosted, self.run.parallel, async |(instance, offering)| {
            let (offer, buckets) = tokio::join!(self.accounts.database_offer(offering, instance.hosting.major(), at), self.buckets(offering, &instance.shares, state));
            let mut findings = self.offered(instance.address(), offer.map(|offer| offer.map(|database| Offer { database: Some(database), .. }))).into_iter().collect::<Findings>();
            let (buckets, read) = findings.settle(instance.address(), buckets).unwrap_or_default();
            findings.extend([read]);
            (buckets, findings)
        });
        Findings::gathered(read.await)
    }

    async fn buckets(&self, offering: &HostedService, shares: &[Share], state: Option<&Snapshot>) -> Result<(Vec<BucketEvidence>, Findings), DeploymentError> {
        let Some(storage) = self.accounts.service_storage(offering).await? else { return Ok(<_>::default()) };
        let policies = shares.iter().filter(|share| self.concerns(&share.owner.clone().into())).filter_map(|share| match &share.kind {
            ShareKind::Bucket(policy) => Some((share, policy)),
            ShareKind::Database { .. } | ShareKind::Identity(_) | ShareKind::Prefix => None,
        });
        let read = each(policies, self.run.parallel, async |(share, policy)| {
            let (owner, name) = (share.owner.clone(), share.object().to_owned());
            let recorded = state.filter(|state| state.work(&owner).is_some());
            match storage.read(Lookup::Id(&name)).await {
                Err(error) => (None, Findings::from((owner, DeploymentError::from(error)))),
                Ok(Some(bucket)) => {
                    let standing = storage.compare(&bucket, &bucket_spec(policy)).status();
                    let declared = (!share.is_read()).then_some(policy);
                    let fields = recorded.map(|state| BTreeMap::from([(Some(name.clone()), object_storage::fields(&owner, declared, state, &bucket.observed))]));
                    let findings = fields.map(|fields| (owner.clone(), ResourceObservation { fields, ..ObservedState::Current.into() })).into_iter().collect::<Findings>();
                    (Some(BucketEvidence { owner, offering: offering.clone(), name, standing, bucket: bucket.observed }), findings)
                }
                Ok(None) => match share.origin.id() {
                    Some(id) => (None, Findings::lost(owner, format!("{id} is gone at its supplier"))),
                    None => {
                        let mut findings = recorded.map(|_| (owner.clone(), ResourceObservation::lost(ObservedState::Current))).into_iter().collect::<Findings>();
                        findings.extend([Note::MissingBucket { bucket: owner, name }]);
                        (None, findings)
                    }
                },
            }
        });
        Ok(Findings::gathered(read.await))
    }

    // --- [ENTRANCES]

    async fn zones(&self, state: Option<&Snapshot>) -> (Vec<Observation<Zone>>, BTreeMap<ZoneId, String>, Findings) {
        let environment = self.environment;
        let zones = environment.served_zones(&self.intent.routes).into_iter().filter(|zone| self.concerns(&zone.id().into()));
        let read = each(zones, self.run.parallel, async |zone| {
            let opened = self.accounts.zone_client(zone).await;
            let ttl = zone.managed().and(environment.ingress.as_ref()).map(|ingress| ingress.ttl);
            let refusal = ttl.and_then(|ttl| opened.as_ref().ok()?.check_ttl(ttl.into()).err());
            (zone.id(), opened.map(|client| client.zone().clone()), refusal)
        });
        let (mut findings, mut unsupported) = (Findings::default(), BTreeMap::new());
        let zones = read.await.into_iter().filter_map(|(zone, opened, refusal)| {
            unsupported.extend(refusal.map(|refusal| (zone.clone(), refusal.to_string())));
            findings.settle(zone, opened)
        });
        let zones = zones.collect_vec();
        let declared = dns::declared(environment).filter(|(address, ..)| self.concerns(&address.clone().into()));
        let compared = declared.filter_map(|(address, zone, origin)| {
            let serving = zones.iter().find(|serving| serving.observed.serves(zone.id().domain().as_ref()))?;
            let compared = state?.compare_zone(&address, origin, serving);
            Some((address, compared))
        });
        findings.extend(compared);
        (zones, unsupported, findings)
    }

    async fn tunnels(&self, state: &Snapshot) -> (BTreeMap<Address, Option<Observation<Tunnel>>>, Findings) {
        let tunnels = edge::tunnels(self.environment).into_keys().filter(|address| self.concerns(&address.clone().into()));
        let read = each(tunnels, self.run.parallel, async |address| {
            let mut findings = Findings::default();
            let Some(tunnel) = findings.settle(address.clone(), self.observe_tunnel(&address, state).await) else { return (None, findings) };
            let compared = match &tunnel {
                Some(tunnel) => Some(self.compare_tunnel(state, &address, self.intent.routes.iter(), tunnel)),
                None => state.acquired(&address, &Origin::Create, None).ok().flatten().map(|object| ResourceObservation::absent(Some(&object), None)),
            };
            findings.extend([Findings::read(compared.map(|compared| (address.clone(), compared)))]);
            (Some((address, tunnel)), findings)
        });
        Findings::gathered(read.await)
    }

    // --- [CLUSTERS]

    async fn clusters(&self, state: &Snapshot) -> (BTreeMap<Address, namespaces::Contents>, Findings) {
        let is_open = |subject: &Subject| self.concerns(subject) && self.missing.iter().all(|missing| missing.refusal.at.subject != *subject);
        let clusters = self.environment.clusters.iter().map(|cluster| (Address::from(&cluster.id), cluster)).filter(|(address, _)| is_open(&address.clone().into()));
        let read = each(clusters, self.run.parallel, async |(address, cluster)| {
            let mut findings = Findings::default();
            let Some((observation, contents)) = findings.settle(address.clone(), self.observe_cluster(cluster, state).await) else { return (None, findings) };
            findings.extend(contents.iter().flat_map(|contents| &contents.lost).map(|(volume, reason)| Findings::lost(volume.clone(), reason.clone())));
            findings.extend([Findings::read([(address.clone(), observation)])]);
            (contents.map(|contents| (address, contents)), findings)
        });
        Findings::gathered(read.await)
    }

    // --- [STORAGE]

    async fn assets(
        &self,
        assets: Vec<(Address, Result<storage::Observed<'project>, DeploymentError>)>,
        hosts: &[(&machine::Machine, Result<Access<Seen>, DeploymentError>)],
        state: &Snapshot,
    ) -> ((BTreeMap<Address, Option<Observation<AssetDetails>>>, BTreeSet<Option<Name>>), Findings) {
        let servers = hosts.iter().filter_map(|(machine, seen)| Some((machine.id.name(), seen.as_ref().ok()?.instance.as_ref()?))).collect::<BTreeMap<_, _>>();
        let read = each(assets, self.run.parallel, async |(address, asset)| {
            let mut findings = Findings::default();
            let Some(asset) = findings.settle(address.clone(), asset) else { return (None, findings) };
            let restarted = asset.restarted(state, |name| servers.get(name).copied()).await;
            let restarted = findings.settle(address.child(Segment::Attachment), restarted).flatten();
            findings.extend([Findings::offered(&address, None, asset.quotas), Findings::read(asset.parts)]);
            (Some(((address, asset.found), restarted)), findings)
        });
        Findings::gathered(read.await)
    }

    async fn guest_disks(&self, inventory: &Inventory, machines: &BTreeMap<Name, Reached>, state: &Snapshot) -> Findings {
        let filesystems = self.environment.disks.iter().filter(|disk| !disk.detached).filter_map(|disk| {
            let (address, filesystem) = (Address::from(&disk.id), disk.filesystem?);
            let asset = inventory.assets.get(&address)?.as_ref()?;
            Some((address, filesystem, asset, machines.get(disk.on.name())?, inventory.machines.get(disk.on.name())?.server.as_ref()?))
        });
        let observed = each(filesystems, self.run.parallel, async |(address, filesystem, asset, reached, server)| {
            let observing = async {
                let Some(guest) = storage::filesystems::GuestDisk::of(&address, asset, server)? else { return Ok(ObservedState::Differs(NEBTreeSet::new("mount".to_owned())).into()) };
                guest.observe(self, &reached.connection.clone().into(), filesystem, state).await
            };
            (address.child(Segment::Filesystem), observing.await)
        });
        Findings::read(observed.await)
    }

    // --- [MACHINES]

    fn runs_containers(&self, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> bool {
        let is_here = |(workload, places): (Address, &dyn Located)| workload.kind() != Kind::Daemon && places.places().machines().any(|on| on == machine);
        let builds = self.environment.machines.iter().any(|declared| declared.id == *machine && self.environment.builds.reserves(declared));
        let is_used = builds || self.intent.entrances.contains(machine) || self.intent.places().any(is_here);
        is_used || state.record(&StepKind::Runtime(machine.name()).into()).and_then(|record| record.outputs_of::<Runtime>()?.engine.as_ref()).is_some()
    }

    async fn observe_machine(&self, machine: &machine::Machine, state: &Snapshot) -> Result<Access<Seen>, DeploymentError> {
        let Access { instance, connection, provision } = self.access(machine, state).await?;
        let reached = async {
            let Some(connection) = connection? else { return Ok(None) };
            let workloads = self.runs_containers(&machine.id, state).then(|| gpu_workloads(&self.project, &self.intent, &machine.id));
            let at = Instant::now();
            let settings = (!self.review.restores()).then(|| HostSettings::read(self, &connection, machine, state));
            let (observed, settings) = tokio::join!(Box::pin(self.observe_host(&connection, workloads.as_ref())), OptionFuture::from(settings));
            let (host, engine) = observed?;
            if self.environment.maintenance.is_some()
                && let Ok(distribution) = &host.machine.distribution.0
                && !zirbana_maintenance::supports(distribution)
            {
                return Err(servers::unsupported(machine, format!("security updates are unavailable on {distribution}")));
            }
            if let Some(refusal) = host.engine_refusal() {
                return Err(servers::unsupported(machine, refusal));
            }
            Ok(Some(Seen { host, settings, reached: Reached { connection, engine, at } }))
        };
        Ok(Access { instance, connection: reached.await, provision })
    }

    // --- [MESHES]

    async fn declared_peers(&self, inventory: &Inventory, reached: &BTreeMap<Name, Reached>, state: &Snapshot) -> (Option<DeclaredMesh>, Findings) {
        let (machines, mut findings) = (&inventory.machines, Findings::default());
        let interfaces = machines.values().filter_map(|machine| machine.host.as_ref()?.connectivity.0.as_ref().ok()).flatten();
        let used = interfaces.flat_map(|interface| interface.addresses.iter().map(network::Address::network)).collect_vec();
        let is_changed = |machine: &Id<{ Kind::Machine }>| self.is_whole() || self.review.machine().is_some_and(|cut| cut.machine == machine);
        let Some(mesh) = findings.settle(&self.environment.id, self.declared_mesh(state, used, is_changed)).flatten() else { return (None, findings) };
        let located = self.reported_hosts(inventory.into(), Some(state));
        let hosts = self.environment.machines.iter().filter_map(|machine| {
            let seen = machines.get(machine.id.name())?;
            let public = Reported { facts: Some(seen.host.as_ref()?), server: seen.server.as_ref() }.public(machine).unwrap_or_default();
            Some((machine.id.clone(), MeshHost::new(located.get(&machine.id.clone().into())?, public)))
        });
        let clients = self.environment.machines.iter().filter_map(|machine| Some((machine.id.clone(), reached.get(machine.id.name())?.connection.clone())));
        let observed = self.operator.observe_mesh(&mesh, &hosts.collect(), &clients.collect(), state).await;
        let (states, notes) = findings.settle(Address::from(Segment::Mesh(mesh.id)), observed).unwrap_or_default();
        findings.extend([Findings::read(states.into_iter().map(|(address, state)| (address, ResourceObservation::from(state))))]);
        findings.extend(notes);
        (Some(mesh), findings)
    }
}

pub(crate) fn gpu_workloads<'intent>(project: &Project, intent: &'intent Intent, machine: &Id<{ Kind::Machine }>) -> GpuWorkloads<'intent> {
    let here = intent.processes.iter().filter(|run| run.on.machines().any(|on| on == machine));
    GpuWorkloads::new(project, here.map(|run| (run, run.on.copies.per_target())))
}

// --- [FAILURES]

pub(crate) fn unread(subject: impl Into<Subject>, reason: impl Into<String>) -> DeploymentError { DeploymentError::reported(FailureClass::Unavailable, reason).at(subject) }

fn covers(whole: &Subject, part: &Subject) -> bool { whole == part || matches!((whole, part), (Subject::Declared(whole), Subject::Declared(part)) if whole.contains(part)) }

fn is_explained(missing: &[Missing], subject: &Subject, error: &AccountError) -> bool {
    let is_cause =
        |missing: &Missing| matches!(error, AccountError::Source(_)) || matches!(error, AccountError::MissingCredential { credential, .. } if missing.credential.as_ref() == Some(credential));
    missing.iter().any(|missing| is_cause(missing) && covers(&missing.refusal.at.subject, subject))
}

pub(crate) fn reasons(failures: &[DeploymentError]) -> BTreeMap<Address, String> {
    let told = failures.iter().flat_map(Unresolved::of).filter_map(|cause| if let Subject::Declared(address) = cause.at?.subject { Some((address, [cause.reason])) } else { None });
    grouped::<_, _, Vec<_>>(told).into_iter().map(|(address, reasons)| (address, reasons.join("\n"))).collect()
}

impl Inventory {
    pub(crate) fn record(&mut self, findings: impl Into<Findings>) {
        let Findings { observations, offers, notes, failures } = findings.into();
        self.observations.extend(observations);
        self.notes.extend(notes);
        for (address, offer) in offers {
            let known = self.offers.remove(&address).unwrap_or_default();
            self.offers.insert(address, known.and(offer));
        }
        failures.into_iter().for_each(|failure| self.fail(failure));
    }

    pub(crate) fn settle<T>(&mut self, subject: impl Into<Subject>, reading: Result<T, impl Into<DeploymentError>>) -> Option<T> { reading.map_err(|source| self.fail(source.into().at(subject))).ok() }

    fn fail(&mut self, failure: DeploymentError) {
        let causes = Unresolved::of(&failure);
        let known = self.failures.iter().flat_map(Unresolved::of).collect_vec();
        let is_known = |cause: &Unresolved| known.iter().any(|known| cause.repeats(known));
        let is_expected =
            matches!(&failure, DeploymentError::At { subject, source: DeploymentError::Foreign(error) } if error.downcast_ref().is_some_and(|error| is_explained(&self.missing, subject, error)));
        if is_expected || causes.iter().all(is_known) {
            return;
        }
        for (address, offer) in &mut self.offers {
            let subject = Subject::from(address.clone());
            let is_told = |reason: &String| causes.iter().any(|cause| cause.reason == *reason && cause.subject().is_some_and(|part| covers(&subject, part)));
            offer.unread = offer.unread.take().filter(|reason| !is_told(reason));
        }
        self.failures.push(failure);
    }

    pub(crate) fn narrow(&mut self, concerns: impl Fn(&Subject) -> bool) {
        let is_ours = |address: &Address| concerns(&address.clone().into());
        let is_outside = |name: &Name| !is_ours(&Segment::Machine(name.clone()).into());
        self.failures.retain(|failure| Unresolved::of(failure).iter().any(|cause| cause.subject().is_none_or(&concerns)));
        self.missing.retain(|missing| concerns(&missing.refusal.at.subject));
        self.assets.retain(|address, _| is_ours(address));
        self.offers.retain(|address, _| is_ours(address));
        self.buckets.retain(|evidence| is_ours(&evidence.owner));
        self.excluded.retain(|_, members| members.iter().any(|member| !is_outside(member)));
        self.outside = self.machines.keys().filter(|name| is_outside(name)).cloned().collect();
    }

    // --- [OBSERVATION]

    fn operator_access(&self, environment: &Environment, whole: bool) -> (BTreeMap<Name, Vec<Name>>, Findings) {
        let exposed = environment.networks.iter().flat_map(|network| environment.public_ssh(network).map(move |(machine, port)| (network, &machine.id, port)));
        let affected = exposed.filter_map(|(network, machine, port)| {
            let access = self.connectivity.get(network.id.name())?.internet_access.as_ref()?;
            let member = self.machines.get(machine.name())?;
            match &member.host {
                None if member.server.is_some() && member.provision.is_none() && !access.admits_operators(port) => Some(Either::Left((network.id.name().clone(), [machine.name().clone()]))),
                Some(host) if whole => {
                    let caller = host.login?.0.ip();
                    access.shuts_out(caller, port).then(|| {
                        let reason =
                            format!("closing its former rules would shut out {caller}, from where this run logs in to {machine}. Add it to `operators`, or run `apply` from an address in them");
                        Either::Right(refused(&StepKind::FirewallRelease(network.id.name()).into(), reason))
                    })
                }
                Some(_) | None => None,
            }
        });
        let (excluded, shut_out): (Vec<_>, Findings) = affected.partition_map(identity);
        (grouped(excluded), shut_out)
    }

    // --- [ANSWERS]

    pub(crate) fn platform(&self, machine: &Name) -> Option<Platform> {
        let architecture = self.machines.get(machine)?.architectures().iter().exactly_one().ok()?;
        Some(platforms::new(Os::Linux, architecture.clone(), None))
    }

    pub(crate) fn is_silent(&self, machine: &Name) -> bool {
        self.machines.get(machine).is_none_or(|machine| machine.provision.is_none() && machine.host.as_ref().is_none_or(|host| host.docker.is_silent()))
    }

    pub(crate) fn excluded_operators(&self) -> impl Iterator<Item = &Name> { self.excluded.keys() }

    pub fn is_partial(&self) -> bool { self.unresolved().next().is_some() }

    pub(crate) fn is_blocked(&self) -> bool { self.unscheduled.is_some() || self.unresolved().any(|unresolved| unresolved.address().is_none()) }

    pub(crate) fn unresolved(&self) -> impl Iterator<Item = Unresolved> {
        let failures = self.unscheduled.iter().chain(&self.failures).flat_map(Unresolved::of);
        let missing = self.missing.iter().map(|missing| Unresolved::from(&missing.refusal));
        let buckets = self.buckets.iter().filter(|evidence| evidence.standing != SyncStatus::Synced);
        let buckets = buckets.map(|BucketEvidence { owner, name, standing, .. }| {
            let class = if matches!(standing, SyncStatus::Refused(_)) { FailureClass::Refused } else { FailureClass::Unavailable };
            Unresolved { at: Some(owner.clone().into()), class, reason: format!("its bucket {name} {standing}") }
        });
        let ordered = self.machines.iter().filter(|(name, machine)| !self.outside.contains(*name) && matches!(machine.provision, Some(Provision::Allocate | Provision::Resize)));
        let orders = ordered.clone().map(|(name, _)| Address::from(StepKind::Machine(name))).collect::<BTreeSet<_>>();
        let is_ordered = move |address: &Address| match StepKind::of(address) {
            Some(StepKind::Server(name)) => self.managed.get(name).is_none_or(hosted::Change::is_due),
            _ => orders.contains(address),
        };
        let unavailable = ordered.filter(|(_, machine)| machine.observed.as_ref().is_some_and(|offering| offering.offer.is_unavailable()));
        let unavailable = unavailable.map(|(name, _)| (StepKind::Machine(name).into(), FailureClass::Unavailable, "the provider reports no available location".to_owned()));
        let obstacles = self.offers.iter().flat_map(|(address, offer)| offer.obstacles().map(move |(class, reason)| (address.clone(), class, reason)));
        let offers = unavailable.chain(obstacles).filter(move |(address, ..)| is_ordered(address));
        let offers = offers.map(|(address, class, reason)| Unresolved { at: Some(address.into()), class, reason: format!("its offer holds it back: {reason}") });
        failures.chain(missing).chain(buckets).chain(offers)
    }
}

// --- [PLACED_MACHINES]

impl Draft<'_> {
    pub(super) fn host_settings(&self, connectivity: Option<&Connectivity<'_>>, state: &Snapshot) -> Findings {
        let hosts = HostReview { operator: self, state, connectivity };
        let observed = self.environment.machines.iter().map(|machine| {
            let (name, runtime) = (machine.id.name(), Address::from(StepKind::Runtime(machine.id.name())));
            let host = self.machines.get(name).zip(self.inventory.machines.get(name)).and_then(|(reached, seen)| Some((&reached.connection, seen.host.as_ref()?, seen.settings.as_ref()?)));
            let reviewed = host.filter(|_| !self.review.is_drift() && self.covers(&runtime.clone().into()));
            let refusals = reviewed.map_or_default(|host| hosts.refusals(machine, host, self.is_whole()));
            let mut findings = refusals.into_iter().map(|refusal| refused(&runtime, refusal.to_string())).collect::<Findings>();
            findings.extend(hosts.observation(machine, host).map(|observation| (runtime, observation)));
            findings
        });
        let mut findings = observed.collect::<Findings>();
        findings.extend(connectivity.into_iter().flat_map(Connectivity::apart));
        findings
    }

    pub(super) async fn hosted_servers(&self, connectivity: &Connectivity<'_>) -> (BTreeMap<Name, hosted::Change>, Findings) {
        let managed = connectivity.placement.resources.instances.iter();
        let managed = managed.filter(|instance| hosted::managed(instance).is_some() && instance.hosting.major().is_some() && self.covers(&instance.address().into()));
        let observed = each(managed, self.run.parallel, async |instance| (instance, hosted::Change::observe(self, self.review.original, connectivity, instance).await)).await;
        let mut findings = Findings::default();
        let changes = observed.into_iter().filter_map(|(instance, change)| {
            let address = instance.address();
            let change = findings.settle(address.clone(), change)?;
            findings.extend([(address.child(Segment::Runtime), change.observation(connectivity.state))]);
            findings.settle(address.clone(), change.supported())?;
            findings.extend(change.admissions().map(|admission| Note::Admission { server: address.clone(), admission }));
            Some((instance.name().clone(), change))
        });
        let changes = changes.collect();
        (changes, findings)
    }

    pub(super) fn undeclared(&self, state: &Snapshot) -> BTreeMap<Address, Stays> {
        let environment = self.environment;
        let leaving = self.topology(state, None).obsolete();
        let undeclared = undeclared(state, environment, |address| declares(&self.intent, address)).into_iter().filter(|address| !leaving.contains(address));
        let users = &self.intended.users;
        let undeclared = undeclared.map(|address| (address.clone(), Stays::of(state, users, &address)));
        let departed = state.departed(environment).map(|machine| (machine.clone(), Stays::lent(users, &machine).unwrap_or(Stays::Read)));
        let former = state.former_machines(environment).map(|machine| ((&machine.id).into(), Stays::Former));
        let awaited = self.inventory.exchange.awaited().into_iter().map(|name| (state.services.address(&name), Stays::Awaited));
        undeclared.chain(departed).chain(former).chain(self.intended.undeclared()).chain(awaited).collect()
    }
}
