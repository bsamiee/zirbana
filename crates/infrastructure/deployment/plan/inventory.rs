use core::{borrow::Borrow, convert::identity, fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::{error::Report, sync::Arc};

use bytesize::ByteSize;
use futures::future::OptionFuture;
use itertools::{Either, Itertools, chain};
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use oci_spec::image::{Arch, Os, Platform};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::errors::{Site, Subject, grouped};
use zirbana::hosting::HostedService;
use zirbana::machine::{self, assets::Asset};
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Origin, Segment};
use zirbana_accounts::{Observation, ProviderError, SyncStatus, quotas::Quota};
use zirbana_compute::machines::{self, Lifecycle, LocalStorage, PowerState};
use zirbana_compute::offers::Offering;
use zirbana_costs::{Gap, Partial, prices::Price};
use zirbana_dns::zones::Zone;
use zirbana_docker::Project;
use zirbana_edge::Tunnel;
use zirbana_machine::facts::network;
use zirbana_managed_databases::offers;
use zirbana_object_storage::buckets::Bucket;
use zirbana_placement::candidates::Assignment;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::{ServicePlacement, Share};
use zirbana_provisioning::desired::ObservedState;
use zirbana_registry::platforms;

use self::holdings::Surveying;
use crate::accounts::compute::terms;
use crate::accounts::requirements::Missing;
use crate::accounts::{AccountError, AssetDetails};
use crate::changes::comparison::Field;
use crate::changes::observation::ResourceObservation;
use crate::clusters::namespaces;
use crate::errors::refused;
use crate::host::each;
use crate::machines::configuration::{HostReview, HostSettings};
use crate::machines::filesystems::hosted::Observed;
use crate::machines::hosts::{Connections, Facts, Provision, Reached, gpu_requests};
use crate::machines::servers::{self, Access};
use crate::machines::storage;
use crate::network::connectivity::Connectivity;
use crate::network::connectivity::callers::CallerPath;
use crate::network::connectivity::hosts::{Reported, Reports};
use crate::network::ingress::{declares, dns, edge};
use crate::network::meshes::DeclaredMesh;
use crate::network::observation::{Network, write_internet_routes};
use crate::operator::Context;
use crate::plan::notes::Note;
use crate::plan::{Draft, Planner};
use crate::retirement::selection::undeclared;
use crate::retirement::services::holds_data;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::{bucket_spec, hosted, object_storage};
use crate::state::copies::CopiedResource;
use crate::state::work::machines::Runtime;
use crate::state::work::meshes::MeshHost;
use crate::state::work::routes::Exposure;
use crate::state::work::steps::StepKind;
use crate::state::{Snapshot, claimed};
use crate::{Cause, DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

mod demand;
mod filesystems;
pub mod holdings;
pub mod rollout;
mod supervision;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [INVENTORY]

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unscheduled: Option<DeploymentError>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub copies: BTreeMap<Address, CopiedResource>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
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
    missing: Vec<Missing>,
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
    pub price: Option<Partial<Price>> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<Partial<Quota>> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<offers::Offer> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unread: Option<String> = None,
}

impl Offer {
    pub fn estimate(&self) -> Option<&Partial<Price>> { self.price.as_ref().or_else(|| Some(&self.database.as_ref()?.estimate)) }

    fn and(self, other: Self) -> Self {
        Self { price: self.price.or(other.price), limits: self.limits.or(other.limits), database: self.database.or(other.database), unread: self.unread.or(other.unread) }
    }

    fn facts(&self) -> impl Iterator<Item = String> {
        let Self { price, limits, database, unread } = self;
        let unread = unread.iter().map(|reason| format!("offer unavailable ({reason})"));
        chain!(price.iter().map(ToString::to_string), database.iter().map(ToString::to_string), limits.iter().flat_map(|limits| &limits.items).map(ToString::to_string), unread)
    }

    fn obstacles(&self) -> impl Iterator<Item = (FailureClass, String)> {
        let restricted = self.database.iter().filter(|offer| !offer.restrictions.is_empty());
        let restricted = restricted.map(|offer| (FailureClass::Refused, offer.restrictions.iter().join(", ")));
        restricted.chain(self.unread.iter().map(|reason| (FailureClass::Unavailable, reason.clone())))
    }
}

// --- [FINDINGS]

#[derive(Debug, derive_more::From, strum::EnumTryAs)]
pub(crate) enum Finding {
    Observation(Address, ResourceObservation),
    Difference(Address, Vec<Field>),
    Offer(Address, Offer),
    Note(Note),
    Failure(DeploymentError),

    // --- [OBJECTS]
    Asset(Address, Option<Observation<AssetDetails>>),
    Bucket(Box<BucketEvidence>),
    Cluster(Address, namespaces::Contents),
    Copy(Address, CopiedResource),
    Filesystem(Address, Observed),
    Server(Name, Box<hosted::Change>),
    Tunnel(Address, Option<Observation<Tunnel>>),
    Zone(Observation<Zone>),

    // --- [PROGRAMS]
    Service(Name, Name, rollout::Service),
    Units(Name, zirbana_service_manager::Observation),
    Leaving(Address, Name),
}

impl From<(Address, DeploymentError)> for Finding {
    fn from((address, failure): (Address, DeploymentError)) -> Self { failure.at(address).into() }
}

impl From<(Address, Result<ResourceObservation, DeploymentError>)> for Finding {
    fn from((address, reading): (Address, Result<ResourceObservation, DeploymentError>)) -> Self {
        match reading {
            Ok(observation) => Self::Observation(address, observation),
            Err(failure) => (address, failure).into(),
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Findings(pub Vec<Finding>);

impl Findings {
    pub(crate) fn observations(&self) -> impl Iterator<Item = (&Address, &ResourceObservation)> { self.0.iter().filter_map(Finding::try_as_observation_ref) }

    pub(crate) fn settle<T>(&mut self, subject: impl Into<Site>, reading: Result<T, impl Into<DeploymentError>>) -> Option<T> {
        reading.map_err(|source| self.0.push(source.into().at(subject).into())).ok()
    }

    pub(crate) fn read<T: Into<Self>>(parts: impl IntoIterator<Item = T>) -> Self {
        let mut findings = parts.into_iter().collect::<Self>();
        let unread = findings.observations().filter_map(|(address, ResourceObservation { state, class, .. })| {
            let ObservedState::Unread(reason) = state else { return None };
            Some(DeploymentError::reported(*class, reason.as_str()).at(address.clone()))
        });
        findings.extend(unread.collect_vec());
        findings
    }

    fn lost(address: Address, reason: String) -> Self { Self::read([(address, ResourceObservation::lost(ObservedState::Unread(reason)))]) }

    fn offered(order: &Address, price: Option<Partial<Price>>, limits: Option<Partial<Quota>>) -> Self {
        let gaps = limits.iter().flat_map(|limits| &limits.gaps);
        let mut findings = gaps.map(|(Gap::Omitted(reason) | Gap::Unread(reason))| Note::UnreadQuota { order: order.clone(), reason: reason.clone() }).collect::<Self>();
        findings.extend((price.is_some() || limits.is_some()).then(|| (order.clone(), Offer { price, limits, .. })));
        findings
    }
}

impl<T: Into<Finding>> From<T> for Findings {
    fn from(finding: T) -> Self { Self(vec![finding.into()]) }
}

impl<T: Into<Self>> From<Option<T>> for Findings {
    fn from(found: Option<T>) -> Self { found.map_or_default(T::into) }
}

impl<T: Into<Self>> From<Result<T, DeploymentError>> for Findings {
    fn from(reading: Result<T, DeploymentError>) -> Self { reading.map_or_else(Self::from, T::into) }
}

impl<T: Into<Self>> Extend<T> for Findings {
    fn extend<Subjects: IntoIterator<Item = T>>(&mut self, subjects: Subjects) { self.0.extend(subjects.into_iter().flat_map(|subject| subject.into().0)); }
}

impl<T: Into<Self>> FromIterator<T> for Findings {
    fn from_iter<Subjects: IntoIterator<Item = T>>(subjects: Subjects) -> Self { Self(subjects.into_iter().flat_map(|subject| subject.into().0).collect()) }
}

// --- [MACHINES]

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
    fn accessed(
        self,
        declared: &machine::Machine,
        seen: Result<Access<((Facts, Option<HostSettings>), Reached)>, DeploymentError>,
        restarts: bool,
        state: &Snapshot,
    ) -> (Self, Option<Reached>, Findings) {
        let (address, mut findings) = (Address::from(&declared.id), Findings::default());
        let is_absent = |error: &&DeploymentError| error.only().and_then(ProviderError::refusal) == Some(zirbana_accounts::Refusal::Absent);
        let loss = seen.as_ref().err().filter(is_absent).filter(|_| state.work(&address).is_some());
        findings.extend(loss.map(|error| (address.clone(), ResourceObservation::lost(ObservedState::Unread(error.to_string())))));
        let Some(Access { instance: server, connection, provision }) = findings.settle(address.clone(), seen) else { return (self, None, findings) };
        let provision = provision.map(|provision| provision.or(restarts.then_some(Provision::Start)));
        let reviewed = provision.as_ref().copied().map_err(|error| error.causes().map(Cause::reason).join("; "));
        findings.extend(server.as_ref().map(|server| (address.clone(), servers::observation(declared, server, reviewed, state))));
        let provision = findings.settle(address.clone(), provision).flatten();
        let (observed, reached) = findings.settle(address.clone(), connection).flatten().unzip();
        let (host, settings) = observed.unzip();
        let holds = |server: &Observation<machines::Machine>| server.observed.power == PowerState::Running && server.observed.lifecycle == Lifecycle::Persistent { local: LocalStorage::Temporary };
        let is_emptied = matches!(provision, Some(Provision::Resize | Provision::Start)) && server.as_ref().is_some_and(holds);
        findings.extend(is_emptied.then_some(Note::EmptiedDisk { machine: address }));
        (Self { server, provision, host, settings: settings.flatten(), ..self }, reached, findings)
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

#[serde_as]
#[derive(Debug, Default, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Demand {
    #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
    #[schemars(with = "BTreeMap<String, usize>")]
    pub workloads: BTreeMap<Kind, usize>,
    pub cpus: Option<Cpus>,
    pub memory: Option<Size>,
    pub gpus: Option<NonZero<u16>>,
    pub unspecified_cpu: usize,
    pub unspecified_memory: usize,
}

impl fmt::Display for Demand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { workloads, cpus, memory, gpus, unspecified_cpu, unspecified_memory } = self;
        let compute = [cpus.map(|count| format!("{count} CPUs")), memory.map(|Size(bytes)| format!("{} memory", ByteSize(bytes.get()))), gpus.map(|count| format!("{count} GPUs"))];
        let unlimited = [(unspecified_cpu, "CPU"), (unspecified_memory, "memory")].into_iter().filter(|(count, _)| **count > 0);
        let unlimited = unlimited.map(|(count, resource)| format!("{count} without a {resource} limit"));
        let workloads = workloads.iter().map(|(kind, count)| format!("{count} × {kind}"));
        let carried = chain!(workloads, compute.into_iter().flatten(), unlimited).pad_using(1, |_| "nothing".to_owned()).join(", ");
        f.write_str(&carried)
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
                writeln!(f, "  {}: {}", subnet.cidr, subnet.machines.iter().format(", "))?;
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

impl From<Vec<Missing>> for Inventory {
    fn from(missing: Vec<Missing>) -> Self { Self { failures: missing.iter().map(|missing| missing.refusal.clone().into()).collect(), missing, ..Self::default() } }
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

impl<'project> Draft<'project> {
    pub(super) async fn survey(&self) -> (Inventory, Connections, BTreeMap<Name, Option<NonZero<u16>>>) {
        let (environment, state, unrecorded) = (self.environment, self.state.as_ref(), Snapshot::default());
        let topology = self.topology(state.unwrap_or(&unrecorded));
        let instances = &self.intent.resources.instances;
        let selected = |address: &Address| self.concerns(address);
        let looking = state.map(|state| {
            let hosts = environment.hosts().filter(move |machine| !state.target(machine.id.name()).is_down());
            let served = instances.iter().filter(|instance| hosted::managed(instance).is_none() || selected(&instance.address()));
            let surveying = Surveying { operator: self, state, instances, .. };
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
        let ((machines, offered), disks, zones, hosted, networks, recorded) =
            tokio::join!(self.machine_offers(), self.disk_prices(), self.zones(), self.hosted_services(), topology.observe(), OptionFuture::from(looking),);
        let mut inventory = Inventory {
            machines,
            networks: environment.networks.clone(),
            overlay: self.mesh().map(ToString::to_string),
            failures: self.inventory.failures.clone(),
            missing: self.inventory.missing.clone(),
            ..Inventory::default()
        };
        [offered, disks, zones, hosted].into_iter().for_each(|findings| inventory.record(findings));
        let networks = inventory.settle(&environment.id, networks).unwrap_or_default();
        inventory.connectivity = networks.into_iter().filter_map(|(name, network)| Some((name.clone(), inventory.settle(Segment::Network(name), network)?))).collect();
        let Some((state, recorded)) = state.zip(recorded) else { return (inventory, Connections::default(), BTreeMap::new()) };
        let (hosts, majors, assets, filesystems, tunnels, clusters, (holdings, conflicts)) = recorded;

        // --- [MACHINES]

        let servers = hosts.iter().filter_map(|(machine, seen)| Some((machine.id.name(), seen.as_ref().ok()?.instance.as_ref()?))).collect();
        let (restarts, assets) = self.assets(assets, &servers, state).await;
        inventory.record(assets);
        let mut connections = Connections::default();
        for (declared, seen) in hosts {
            let name = declared.id.name();
            let (machine, reached, findings) = inventory.machines.remove(name).unwrap_or_default().accessed(declared, seen, restarts.contains(&Some(name.clone())), state);
            inventory.machines.insert(name.clone(), machine);
            connections.0.extend(reached.map(|reached| (name.clone(), reached)));
            inventory.record(findings);
        }
        let (excluded, shut_out) = inventory.operator_access(environment, self.is_whole());
        inventory.excluded = excluded;

        // --- [SERVICES]

        let majors = majors.into_iter().map(|(instance, major)| {
            let (address, offer) = (instance.address(), inventory.offers.get(&instance.address()));
            let major = major.and_then(|major| match major.or_else(|| offer?.database.as_ref()?.default_major) {
                None if hosted::managed(instance).is_some() && offer.is_none_or(|offer| offer.unread.is_none()) =>
                    Err(DeploymentError::refused(instance.name(), "the provider listed no available PostgreSQL major")),
                major => Ok(major),
            });
            (instance.name().clone(), inventory.settle(address, major).flatten())
        });
        let majors = majors.collect();
        let login = |name: &Name| connections.get(name).map(|reached| &reached.connection);
        let (guests, routes, (mesh, joined)) =
            tokio::join!(self.guest_disks(&inventory, &connections, state), topology.observations(&inventory.connectivity, login), self.declared_peers(&inventory, &connections, state));
        let filesystems = filesystems.into_iter().map(|(address, reviewed)| Findings::of_filesystem(address, reviewed)).collect();
        let (refused, routes): (Vec<_>, Vec<_>) = routes.into_iter().partition(|(_, part)| part.class == FailureClass::Refused);
        let findings = [shut_out, guests, routes.into_iter().collect(), Findings::read(refused), joined, filesystems, tunnels, clusters, conflicts.into_iter().collect()];
        findings.into_iter().for_each(|findings| inventory.record(findings));
        (Inventory { holdings, mesh, ..inventory }, connections, majors)
    }

    // --- [OFFERS]

    fn offered(&self, address: Address, answer: Result<Option<Offer>, impl Borrow<AccountError>>) -> Option<(Address, Offer)> {
        let offer = match answer {
            Ok(offer) => offer,
            Err(error) => {
                let error: &AccountError = error.borrow();
                (!is_explained(&self.inventory.missing, &address.clone().into(), error)).then(|| Offer { unread: Some(Report::new(error).to_string()), .. })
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

    async fn hosted_services(&self) -> Findings {
        let at = Timestamp::now();
        let hosted = self.intent.resources.instances.iter().filter_map(|instance| Some((instance, instance.hosting.provider()?)));
        let hosted = hosted.filter(|(instance, _)| self.concerns(&instance.address()));
        let read = each(hosted, self.run.parallel, async |(instance, offering)| {
            let (offer, buckets) = tokio::join!(self.accounts.database_offer(offering, instance.hosting.major(), at), self.buckets(offering, &instance.shares));
            let offer = self.offered(instance.address(), offer.map(|offer| offer.map(|database| Offer { database: Some(database), .. })));
            [Findings::from(offer), buckets.map_err(|error| error.at(instance.address())).into()].into_iter().collect::<Findings>()
        });
        read.await.into_iter().collect()
    }

    async fn buckets(&self, offering: &HostedService, shares: &[Share]) -> Result<Findings, DeploymentError> {
        let Some(storage) = self.accounts.service_storage(offering).await? else { return Ok(Findings::default()) };
        let policies = shares.iter().filter(|share| self.concerns(&share.owner)).filter_map(|share| Some((share, share.kind.try_as_bucket_ref()?)));
        let read = each(policies, self.run.parallel, async |(share, policy)| {
            let (owner, name) = (share.owner.clone(), share.object().to_owned());
            let recorded = self.state.as_ref().filter(|state| state.work(&owner).is_some());
            let read = storage.read(zirbana_accounts::Lookup::Id(&name)).await.map_err(|error| DeploymentError::from(error).at(owner.clone()))?;
            let Some(bucket) = read else {
                let lost = recorded.map(|_| (owner.clone(), ResourceObservation::lost(ObservedState::Current)));
                return Ok(match share.origin.id() {
                    Some(id) => Findings::lost(owner, format!("{id} is gone at its supplier")),
                    None => [Findings::from(lost), Note::MissingBucket { bucket: owner, name }.into()].into_iter().collect(),
                });
            };
            let standing = storage.compare(&bucket, &bucket_spec(policy)).status();
            let class = match standing {
                SyncStatus::Synced => None,
                SyncStatus::Refused(_) => Some(FailureClass::Refused),
                SyncStatus::Progressing | SyncStatus::OutOfSync => Some(FailureClass::Unavailable),
            };
            let failure = class.map(|class| DeploymentError::reported(class, format!("its bucket {name} {standing}")).at(owner.clone()));
            let compared = recorded.map(|state| (owner.clone(), ResourceObservation::from(ObservedState::Current).with_fields(object_storage::fields(share, state, &bucket.observed))));
            let evidence = Box::new(BucketEvidence { owner, offering: offering.clone(), name, standing, bucket: bucket.observed });
            Ok::<_, DeploymentError>([Findings::from(compared), failure.into(), evidence.into()].into_iter().collect::<Findings>())
        });
        Ok(read.await.into_iter().collect())
    }

    // --- [ENTRANCES]

    async fn zones(&self) -> Findings {
        let (environment, mut findings) = (self.environment, Findings::default());
        let entered = self.intent.routes.iter().filter(|routed| routed.route.is_direct() && routed.route.target.declared().is_some_and(|target| self.includes(&self.selection, &claimed(target))));
        let entered = entered.map(|routed| routed.zone.id()).collect::<BTreeSet<_>>();
        let zones = self.served_zones().into_iter().filter(|zone| self.concerns(&zone.id().into()));
        let zones = each(zones, self.run.parallel, async |zone| (zone, self.accounts.zone_client(zone).await)).await.into_iter().filter_map(|(zone, opened)| {
            let client = findings.settle(zone.id(), opened)?;
            let ttl = zone.managed().filter(|_| entered.contains(zone.id())).and(environment.ingress.as_ref()).map(|ingress| ingress.ttl);
            let refusal = ttl.and_then(|ttl| client.check_ttl(ttl.into()).err());
            findings.extend(refusal.map(|refusal| refused(&zone.id().into(), refusal).at(&environment.id)));
            Some(client.zone().clone())
        });
        let zones = zones.collect_vec();
        let declared = dns::declared(environment).filter(|(address, ..)| self.concerns(address));
        let compared = declared.filter_map(|(address, zone, origin)| {
            let serving = zones.iter().find(|serving| serving.observed.serves(zone.id().domain().as_ref()))?;
            let compared = self.state.as_ref()?.compare_zone(&address, origin, serving);
            Some((address, compared))
        });
        findings.extend(compared);
        findings.extend(zones);
        findings
    }

    async fn tunnels(&self, state: &Snapshot) -> Findings {
        let tunnels = edge::tunnels(self.environment).into_keys().filter(|address| self.concerns(address));
        let read = each(tunnels, self.run.parallel, async |address| {
            let mut findings = Findings::default();
            let Some(tunnel) = findings.settle(address.clone(), self.observe_tunnel(&address, state).await) else { return findings };
            let compared = match &tunnel {
                Some(tunnel) => Some(self.compare_tunnel(state, &address, self.intent.routes.iter(), tunnel)),
                None => state.acquired(&address, &Origin::Create, None).ok().flatten().map(|object| ResourceObservation::absent(Some(&object), None)),
            };
            findings.extend([Findings::read(compared.map(|compared| (address.clone(), compared))), (address, tunnel).into()]);
            findings
        });
        read.await.into_iter().collect()
    }

    // --- [CLUSTERS]

    async fn clusters(&self, state: &Snapshot) -> Findings {
        let is_open = |address: &Address| self.concerns(address) && self.inventory.missing.iter().all(|missing| missing.refusal.at.subject.try_as_declared_ref() != Some(address));
        let clusters = self.environment.clusters.iter().map(|cluster| (Address::from(&cluster.id), cluster)).filter(|(address, _)| is_open(address));
        let read = each(clusters, self.run.parallel, async |(address, cluster)| {
            let mut findings = Findings::default();
            let Some((observation, contents)) = findings.settle(address.clone(), self.observe_cluster(cluster, state).await) else { return findings };
            findings.extend(contents.iter().flat_map(|contents| &contents.lost).map(|(volume, reason)| Findings::lost(volume.clone(), reason.clone())));
            findings.extend([Findings::read([(address.clone(), observation)])]);
            findings.extend(contents.map(|contents| (address, contents)));
            findings
        });
        read.await.into_iter().collect()
    }

    // --- [STORAGE]

    async fn assets(
        &self,
        assets: Vec<(Address, Result<storage::Observed<'project>, DeploymentError>)>,
        servers: &BTreeMap<&Name, &Observation<machines::Machine>>,
        state: &Snapshot,
    ) -> (BTreeSet<Option<Name>>, Findings) {
        let read = each(assets, self.run.parallel, async |(address, asset)| {
            let mut findings = Findings::default();
            let Some(asset) = findings.settle(address.clone(), asset) else { return (None, findings) };
            let restarted = asset.restarted(state, |name| servers.get(name).copied()).await;
            let restarted = findings.settle(address.child(Segment::Attachment), restarted).flatten();
            findings.extend([Findings::offered(&address, None, asset.limits), Findings::read(asset.parts), (address, asset.found).into()]);
            (restarted, findings)
        });
        read.await.into_iter().unzip()
    }

    async fn guest_disks(&self, inventory: &Inventory, connections: &Connections, state: &Snapshot) -> Findings {
        let filesystems = self.environment.disks.iter().filter(|disk| !disk.detached).filter_map(|disk| {
            let (address, filesystem) = (Address::from(&disk.id), disk.filesystem?);
            let asset = inventory.assets.get(&address)?.as_ref()?;
            Some((address, filesystem, asset, connections.get(disk.on.name())?, inventory.machines.get(disk.on.name())?.server.as_ref()?))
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
        let is_here = |(workload, places): (Address, Assignment)| workload.kind() != Kind::Daemon && places.machines().any(|on| on == machine);
        let builds = self.environment.machines.find(machine).is_some_and(|declared| self.environment.builds.reserves(declared));
        let is_used = builds || self.intent.entrances.contains(machine) || self.intent.places().any(is_here);
        is_used || state.record(&StepKind::Runtime(machine.name()).into()).and_then(|record| record.outputs_of::<Runtime>()?.as_ref()).is_some()
    }

    async fn observe_machine(&self, machine: &machine::Machine, state: &Snapshot) -> Result<Access<((Facts, Option<HostSettings>), Reached)>, DeploymentError> {
        let Access { instance, connection, provision } = self.access(machine, state).await?;
        let reached = async {
            let Some(connection) = connection? else { return Ok(None) };
            let workloads = self.runs_containers(&machine.id, state).then(|| gpu_workloads(&self.project, &self.intent, &machine.id));
            let settings = (!self.review.restores()).then(|| HostSettings::read(self, &connection, machine, state));
            let (observed, settings) = tokio::join!(Box::pin(self.observe_host(connection.clone(), workloads.as_ref())), OptionFuture::from(settings));
            let (facts, reached) = observed?;
            if self.environment.maintenance.is_some()
                && let Ok(distribution) = &facts.machine.distribution.0
                && !zirbana_maintenance::supports(distribution)
            {
                return Err(servers::unsupported(machine, format!("security updates are unavailable on {distribution}")));
            }
            if let Some(refusal) = facts.engine_refusal() {
                return Err(servers::unsupported(machine, refusal));
            }
            Ok(Some(((facts, settings), reached)))
        };
        Ok(Access { instance, connection: reached.await, provision })
    }

    // --- [MESHES]

    async fn declared_peers(&self, inventory: &Inventory, connections: &Connections, state: &Snapshot) -> (Option<DeclaredMesh>, Findings) {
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
        let clients = self.environment.machines.iter().filter_map(|machine| Some((machine.id.clone(), connections.get(machine.id.name())?.connection.clone())));
        let observed = self.operator.observe_mesh(&mesh, &hosts.collect(), &clients.collect(), state).await;
        let (states, notes) = findings.settle(Address::from(Segment::Mesh(mesh.id)), observed).unwrap_or_default();
        findings.extend([Findings::read(states.into_iter().map(|(address, state)| (address, ResourceObservation::from(state))))]);
        findings.extend(notes);
        (Some(mesh), findings)
    }
}

pub(crate) fn gpu_workloads(project: &Project, intent: &Intent, machine: &Id<{ Kind::Machine }>) -> BTreeMap<String, NonZero<u16>> {
    let here = intent.processes.iter().filter(|run| run.on.machines().any(|on| on == machine));
    gpu_requests(project, here.map(|run| (run, run.on.copies.per_target())))
}

// --- [FAILURES]

pub(crate) fn unread(subject: impl Into<Site>, reason: impl fmt::Display) -> DeploymentError { DeploymentError::reported(FailureClass::Unavailable, reason.to_string()).at(subject) }

fn covers(whole: &Subject, part: &Subject) -> bool { whole == part || matches!((whole, part), (Subject::Declared(whole), Subject::Declared(part)) if whole.contains(part)) }

fn is_explained(missing: &[Missing], subject: &Subject, error: &AccountError) -> bool {
    let is_cause =
        |missing: &Missing| matches!(error, AccountError::Source(_)) || matches!(error, AccountError::MissingCredential { credential, .. } if missing.credential.as_ref() == Some(credential));
    missing.iter().any(|missing| is_cause(missing) && covers(&missing.refusal.at.subject, subject))
}

impl Cause {
    pub(crate) fn part(&self) -> Option<Address> { self.site()?.subject.try_as_declared().filter(|address| !matches!(address.root(), Segment::Environment(_))) }

    fn repeats(&self, known: &Self) -> bool {
        let is_within = match (known.site(), self.site()) {
            (Some(known), Some(site)) => covers(&known.subject, &site.subject),
            (known, site) => known == site,
        };
        is_within && known.reason().to_string() == self.reason().to_string()
    }
}

impl Inventory {
    pub(crate) fn record(&mut self, findings: impl Into<Findings>) {
        for finding in findings.into().0 {
            match finding {
                Finding::Observation(address, observation) => drop(self.observations.insert(address, observation)),
                Finding::Offer(address, offer) => {
                    let known = self.offers.remove(&address).unwrap_or_default();
                    self.offers.insert(address, known.and(offer));
                }
                Finding::Note(note) => self.notes.push(note),
                Finding::Failure(failure) => self.fail(failure),
                Finding::Difference(..) => (),
                Finding::Asset(address, asset) => drop(self.assets.insert(address, asset)),
                Finding::Bucket(bucket) => self.buckets.push(*bucket),
                Finding::Cluster(address, contents) => drop(self.contents.insert(address, contents)),
                Finding::Copy(owner, copied) => drop(self.copies.insert(owner, copied)),
                Finding::Filesystem(address, observed) => drop(self.hosted.insert(address, observed)),
                Finding::Server(instance, change) => drop(self.managed.insert(instance, *change)),
                Finding::Tunnel(address, tunnel) => drop(self.tunnels.insert(address, tunnel)),
                Finding::Zone(zone) => self.zones.push(zone),
                Finding::Service(machine, instance, service) => drop(self.machines.entry(machine).or_default().services.insert(instance, service)),
                Finding::Units(machine, units) => drop(self.units.insert(machine, units)),
                Finding::Leaving(address, machine) => drop(self.leaving.insert(address, machine)),
            }
        }
    }

    pub(crate) fn settle<T>(&mut self, subject: impl Into<Site>, reading: Result<T, impl Into<DeploymentError>>) -> Option<T> { reading.map_err(|source| self.fail(source.into().at(subject))).ok() }

    fn fail(&mut self, failure: DeploymentError) {
        let is_known = |cause: &Cause| self.failures.iter().flat_map(DeploymentError::causes).any(|known| cause.repeats(known));
        let is_explained = |cause: &Cause| cause.site().zip(cause.exact()).is_some_and(|(site, error)| is_explained(&self.missing, &site.subject, error));
        if failure.causes().all(is_explained) || failure.causes().all(is_known) {
            return;
        }
        for (address, offer) in &mut self.offers {
            let subject = Subject::from(address.clone());
            let is_told = |reason: &String| failure.causes().any(|cause| cause.reason().to_string() == *reason && cause.site().is_some_and(|site| covers(&subject, &site.subject)));
            offer.unread = offer.unread.take().filter(|reason| !is_told(reason));
        }
        self.failures.push(failure);
    }

    pub(crate) fn located(self, context: &Context<'_>) -> Self {
        let locate = |failure| context.located(failure);
        Self { unscheduled: self.unscheduled.map(locate), failures: self.failures.into_iter().map(locate).collect(), ..self }
    }

    pub(crate) fn narrow(&mut self, is_ours: impl Fn(&Address) -> bool) {
        let is_outside = |name: &Name| !is_ours(&Segment::Machine(name.clone()).into());
        self.failures.retain(|failure| failure.causes().any(|cause| cause.site().is_none_or(|site| site.subject.try_as_declared_ref().is_none_or(&is_ours))));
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

    pub(crate) fn host(&self, machine: &Name) -> Option<&Facts> { self.machines.get(machine)?.host.as_ref() }

    pub(crate) fn platform(&self, machine: &Name) -> Option<Platform> {
        let architecture = self.machines.get(machine)?.architectures().iter().exactly_one().ok()?;
        Some(platforms::new(Os::Linux, architecture.clone(), None))
    }

    pub(crate) fn is_silent(&self, machine: &Name) -> bool {
        self.machines.get(machine).is_none_or(|machine| machine.provision.is_none() && machine.host.as_ref().is_none_or(|host| host.docker.is_silent()))
    }

    pub(crate) fn excluded_operators(&self) -> impl Iterator<Item = &Name> { self.excluded.keys() }

    pub(crate) fn is_partial(&self) -> bool { self.unresolved().next().is_some() }

    pub(crate) fn is_blocked(&self) -> bool { self.unscheduled.is_some() || self.unresolved().any(|cause| cause.part().is_none()) }

    pub(crate) fn unresolved(&self) -> impl Iterator<Item = Cause> {
        let failures = self.unscheduled.iter().chain(&self.failures).flat_map(DeploymentError::causes).cloned();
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
        let offers = offers.map(|(address, class, reason)| DeploymentError::reported(class, format!("its offer holds it back: {reason}")).at(address));
        let offers = offers.flat_map(|obstacle| obstacle.causes().cloned().collect_vec());
        failures.chain(offers)
    }
}

// --- [PLACED_MACHINES]

impl Draft<'_> {
    pub(super) fn host_settings(&self, connectivity: Option<&Connectivity<'_>>, state: &Snapshot) -> Findings {
        let hosts = HostReview { operator: self, state, connectivity };
        let observed = self.environment.machines.iter().map(|machine| {
            let (name, runtime) = (machine.id.name(), Address::from(StepKind::Runtime(machine.id.name())));
            let host = self.inventory.machines.get(name).and_then(|seen| Some((seen.host.as_ref()?, seen.settings.as_ref()?)));
            let reviewed = host.filter(|_| !self.review.is_drift() && self.covers(&runtime));
            let refusals = reviewed.map_or_default(|host| hosts.refusals(machine, host, self.is_whole()));
            let mut findings = refusals.into_iter().map(|refusal| refused(&runtime, refusal.to_string())).collect::<Findings>();
            findings.extend(hosts.observation(machine, host).map(|observation| (runtime, observation)));
            findings
        });
        let mut findings = observed.collect::<Findings>();
        findings.extend(connectivity.into_iter().flat_map(Connectivity::apart));
        findings
    }

    pub(super) async fn hosted_servers(&self, connectivity: &Connectivity<'_>) -> Findings {
        let managed = connectivity.placement.resources.instances.iter();
        let managed = managed.filter(|instance| hosted::managed(instance).is_some() && instance.hosting.major().is_some() && self.covers(&instance.address()));
        let observed = each(managed, self.run.parallel, async |instance| {
            let (address, mut findings) = (instance.address(), Findings::default());
            let Some(change) = findings.settle(address.clone(), hosted::Change::observe(self, self.review.original, connectivity, instance).await) else { return findings };
            findings.extend([(address.child(Segment::Runtime), change.observation(connectivity.state))]);
            let Some(()) = findings.settle(address.clone(), change.supported()) else { return findings };
            findings.extend(change.admissions().map(|admission| Note::Admission { server: address.clone(), admission }));
            findings.extend([(instance.name().clone(), Box::new(change))]);
            findings
        });
        observed.await.into_iter().collect()
    }

    pub(super) fn undeclared(&self, state: &Snapshot) -> BTreeMap<Address, Stays> {
        let environment = self.environment;
        let leaving = self.topology(state).obsolete();
        let undeclared = undeclared(state, environment, |address| declares(&self.intent, address)).into_iter().filter(|address| !leaving.contains(address));
        let users = &self.intended.users;
        let undeclared = undeclared.map(|address| (address.clone(), Stays::of(state, users, &address)));
        let departed = state.departed(environment).map(|machine| (machine.clone(), Stays::lent(users, &machine).unwrap_or(Stays::Read)));
        let former = state.former_machines(environment).map(|machine| ((&machine.id).into(), Stays::Former));
        let awaited = self.inventory.exchange.awaited().into_iter().map(|name| (state.services.address(&name), Stays::Awaited));
        undeclared.chain(departed).chain(former).chain(self.intended.undeclared()).chain(awaited).collect()
    }
}
