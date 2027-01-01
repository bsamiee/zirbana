use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bytesize::ByteSize;
use futures::future::OptionFuture;
use itertools::{Itertools, chain};
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use oci_spec::image::{Arch, Os, Platform};
use serde::Serialize;
use serde_with::{DisplayFromStr, serde_as};
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::hosting::HostedService;
use zirbana::machine::{self, assets::Asset};
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Origin, Segment};
use zirbana_accounts::{Observation, ProviderError, SyncStatus, quotas::Quota};
use zirbana_compute::machines::{self, Lifecycle, LocalStorage, PowerState};
use zirbana_compute::offers;
use zirbana_costs::{Gap, Partial, prices::Price};
use zirbana_dns::zones::Zone;
use zirbana_docker::Project;
use zirbana_edge::Tunnel;
use zirbana_firewall::{Change, Policy};
use zirbana_machine::facts::network;
use zirbana_object_storage::buckets::Bucket;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::{ServicePlacement, Share};
use zirbana_provisioning::desired::ObservedState;
use zirbana_registry::platforms;
use zirbana_virtual_networks::resources::InternetAccess;

use self::holdings::{Holdings, Surveying};
use crate::accounts::AssetDetails;
use crate::accounts::compute::terms;
use crate::changes::observation::{Field, ResourceObservation};
use crate::clusters;
use crate::errors::failure::report;
use crate::errors::refused;
use crate::filesystems::hosted::{Observed, Reviewed};
use crate::host::each;
use crate::machines::configuration::HostSettings;
use crate::machines::hosts::{Engine, Facts, Provision, gpu_requests};
use crate::machines::servers::{self, Access};
use crate::machines::storage;
use crate::network::connectivity::Connectivity;
use crate::network::connectivity::callers::CallerPath;
use crate::network::connectivity::hosts::{Reported, Reports};
use crate::network::ingress::{declares, dns, edge};
use crate::network::meshes::DeclaredMesh;
use crate::network::observation::{Network, write_internet_routes};
use crate::notes::Note;
use crate::observation::cost::Listing;
use crate::operator::Context;
use crate::plan::requirements::Missing;
use crate::plan::{Draft, Planner};
use crate::retirement::data::holds_data;
use crate::retirement::selection::undeclared;
use crate::services::postgres::queues::MessageExchange;
use crate::services::{bucket_spec, hosted, object_storage};
use crate::state::copies::CopiedResource;
use crate::state::work::machines::Runtime;
use crate::state::work::routes::Exposure;
use crate::state::work::steps::StepKind;
use crate::state::{Snapshot, claimed};
use crate::{Cause, DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

mod demand;
pub mod holdings;
mod losses;
pub mod rollout;
mod supervision;

// --- [TYPES] ---------------------------------------------------------------------------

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
    #[serde(skip_serializing_if = "Holdings::is_empty")]
    pub holdings: Holdings,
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

    #[serde(skip)]
    pub(crate) observations: BTreeMap<Address, ResourceObservation>,
    #[serde(skip)]
    pub(crate) hosted: BTreeMap<Address, Observed>,
    #[serde(skip)]
    pub(crate) contents: BTreeMap<Address, clusters::Contents>,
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
}

impl Inventory {
    pub(crate) fn host(&self, machine: &Name) -> Option<&Facts> { self.machines.get(machine)?.host.as_ref() }
    pub(crate) fn engine(&self, machine: &Name) -> Option<&Engine> { self.host(machine)?.engine() }
    pub(crate) fn engines(&self) -> BTreeMap<&Name, &Engine> { self.machines.iter().filter_map(|(name, machine)| Some((name, machine.host.as_ref()?.engine()?))).collect() }

    pub(crate) fn platform(&self, machine: &Name) -> Option<Platform> {
        let architecture = self.machines.get(machine)?.architectures().iter().exactly_one().ok()?;
        Some(platforms::new(Os::Linux, architecture.clone(), None))
    }

    pub(crate) fn is_silent(&self, machine: &Name) -> bool {
        self.machines.get(machine).is_none_or(|machine| machine.provision.is_none() && machine.host.as_ref().is_none_or(|host| host.docker.is_silent()))
    }

    pub(crate) fn is_partial(&self) -> bool { self.unresolved().next().is_some() }
    pub(crate) fn is_blocked(&self) -> bool { self.unscheduled.is_some() || self.unresolved().any(|cause| cause.part().is_none()) }

    pub(crate) fn unresolved(&self) -> impl Iterator<Item = Cause> {
        let failures = self.unscheduled.iter().chain(&self.failures).flat_map(DeploymentError::causes).cloned();
        let machines = self.machines.iter().filter(|(name, machine)| !self.outside.contains(*name) && matches!(machine.provision, Some(Provision::Allocate | Provision::Resize)));
        let machines = machines.map(|(name, machine)| (Address::from(StepKind::Machine(name)), &machine.offer));
        let is_due = move |address: &Address| matches!(StepKind::of(address), Some(StepKind::Server(name)) if self.managed.get(name).is_none_or(hosted::Change::is_due));
        let servers = self.offers.iter().filter(move |(address, _)| is_due(address)).map(|(address, offer)| (address.clone(), offer));
        let obstacles = machines.chain(servers).filter_map(|(address, offer)| Some((address, offer.obstacle()?)));
        let obstacles = obstacles.map(|(address, (class, reason))| DeploymentError::reported(class, format!("its offer holds it back: {reason}")).at(address));
        failures.chain(obstacles.flat_map(|obstacle| obstacle.causes().cloned().collect_vec()))
    }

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

    pub(crate) fn located(self, context: &Context<'_>) -> Self {
        let locate = |failure| context.located(failure);
        Self { unscheduled: self.unscheduled.map(locate), failures: self.failures.into_iter().map(locate).collect(), ..self }
    }

    pub(crate) fn narrow(&mut self, is_ours: impl Fn(&Address) -> bool) {
        let is_outside = |name: &Name| !is_ours(&Segment::Machine(name.clone()).into());
        self.failures.retain(|failure| failure.causes().any(|cause| cause.site().is_none_or(|site| *site.subject.root() == Segment::Backend || is_ours(&site.subject))));
        self.assets.retain(|address, _| is_ours(address));
        self.offers.retain(|address, _| is_ours(address));
        self.buckets.retain(|evidence| is_ours(&evidence.owner));
        self.outside = self.machines.keys().filter(|name| is_outside(name)).cloned().collect();
    }

    fn fail(&mut self, failure: DeploymentError) {
        let is_known = |cause: &Cause| self.failures.iter().flat_map(DeploymentError::causes).any(|known| cause.repeats(known));
        let is_explained = |cause: &Cause| cause.site().is_some_and(|site| self.missing.iter().any(|missing| missing.explains(&site.subject, cause)));
        if failure.causes().all(is_explained) || failure.causes().all(is_known) {
            return;
        }
        let machines = self.machines.iter_mut().map(|(name, machine)| (Address::from(StepKind::Machine(name)), &mut machine.offer));
        for (address, offer) in machines.chain(self.offers.iter_mut().map(|(address, offer)| (address.clone(), offer))) {
            let is_told = |reason: &String| failure.causes().any(|cause| cause.reason().to_string() == *reason && cause.site().is_some_and(|site| address.contains(&site.subject)));
            offer.unread = offer.unread.take().filter(|reason| !is_told(reason));
        }
        self.failures.push(failure);
    }

    pub(crate) fn excluded_operators<'seen>(&'seen self, environment: &'seen Environment) -> impl Iterator<Item = &'seen Name> {
        let is_excluded = |member: &Machine| member.host.is_none() && member.server.is_some() && member.provision.is_none();
        let excluded =
            self.public_logins(environment).filter(move |(_, machine, member, access, port)| is_excluded(member) && !self.outside.contains(machine.name()) && !access.admits_operators(*port));
        excluded.map(|(network, ..)| network)
    }

    fn shut_out(&self, environment: &Environment) -> Findings {
        let shut_out = self.public_logins(environment).filter_map(|(network, machine, member, access, port)| {
            let caller = member.host.as_ref()?.login?.0.ip();
            let reason = format!("closing its former rules would shut out {caller}, from where this run logs in to {machine}. Add it to `operators`, or run `apply` from an address in them");
            access.shuts_out(caller, port).then(|| refused(&StepKind::FirewallRelease(network).into(), reason))
        });
        shut_out.collect()
    }

    fn public_logins<'seen>(&'seen self, environment: &'seen Environment) -> impl Iterator<Item = (&'seen Name, &'seen Id<{ Kind::Machine }>, &'seen Machine, &'seen InternetAccess, NonZero<u16>)> {
        let logins = environment.networks.iter().flat_map(move |network| environment.public_ssh(network).map(move |(machine, port)| (network.id.name(), &machine.id, port)));
        logins.filter_map(move |(network, machine, port)| Some((network, machine, self.machines.get(machine.name())?, self.connectivity.get(network)?.internet_access.as_ref()?, port)))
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
        write!(f, "{}", self.holdings)?;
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

#[report(Clone, Default)]
#[schemars(rename = "ResourceOffer")]
pub struct Offer {
    pub listing: Option<Listing> = None,
    pub limits: Option<Partial<Quota>> = None,
    pub unread: Option<String> = None,
}

impl Offer {
    pub(crate) fn machine(&self) -> Option<&offers::Offer> { self.listing.as_ref()?.try_as_machine_ref() }
    pub(crate) fn estimate(&self) -> Option<&Partial<Price>> { self.listing.as_ref().map(Listing::estimate) }
    fn quotas(&self) -> Option<&[Quota]> { Some(self.limits.as_ref().or_else(|| Some(&self.machine()?.limits))?.items.as_slice()) }
    fn and(self, other: Self) -> Self { Self { listing: self.listing.or(other.listing), limits: self.limits.or(other.limits), unread: self.unread.or(other.unread) } }

    fn facts(&self) -> impl Iterator<Item = String> {
        let Self { listing, limits, unread } = self;
        let unread = unread.iter().map(|reason| format!("offer unavailable ({reason})"));
        chain!(listing.iter().map(ToString::to_string), limits.iter().flat_map(|limits| &limits.items).map(ToString::to_string), unread)
    }

    fn obstacle(&self) -> Option<(FailureClass, String)> {
        let unread = || Some((FailureClass::Unavailable, self.unread.clone()?));
        self.listing.as_ref().and_then(Listing::obstacle).or_else(unread)
    }
}

// --- [OBSERVATIONS]

#[derive(Debug, derive_more::From, strum::EnumTryAs)]
pub(crate) enum Finding {
    Observation(Address, ResourceObservation),
    Difference(Address, Vec<Field>),
    Offer(Address, Offer),
    Note(Note),
    Failure(DeploymentError),

    Asset(Address, Option<Observation<AssetDetails>>),
    Bucket(Box<BucketEvidence>),
    Cluster(Address, clusters::Contents),
    Copy(Address, CopiedResource),
    Filesystem(Address, Observed),
    Server(Name, Box<hosted::Change>),
    Tunnel(Address, Option<Observation<Tunnel>>),
    Zone(Observation<Zone>),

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
    pub(crate) fn read<T: Into<Self>>(parts: impl IntoIterator<Item = T>) -> Self {
        let mut findings = parts.into_iter().collect::<Self>();
        let unread = findings.observations().filter_map(|(address, ResourceObservation { state, class, .. })| {
            let ObservedState::Unread(reason) = state else { return None };
            Some(DeploymentError::reported(*class, reason.as_str()).at(address.clone()))
        });
        findings.extend(unread.collect_vec());
        findings
    }

    pub(crate) fn observations(&self) -> impl Iterator<Item = (&Address, &ResourceObservation)> { self.0.iter().filter_map(Finding::try_as_observation_ref) }

    pub(crate) fn settle<T>(&mut self, subject: impl Into<Site>, reading: Result<T, impl Into<DeploymentError>>) -> Option<T> {
        reading.map_err(|source| self.0.push(source.into().at(subject).into())).ok()
    }

    fn of_filesystem(address: Address, Reviewed { observed, estimate, limits, loses_backups, parts }: Reviewed) -> Self {
        let backups = loses_backups.then(|| Note::RemainingBackups { filesystem: address.clone() });
        [Self::read(parts), Self::offered(&address, estimate, limits), backups.into(), (address, observed).into()].into_iter().collect()
    }

    fn offered(order: &Address, price: Option<Partial<Price>>, limits: Option<Partial<Quota>>) -> Self {
        let gaps = limits.iter().flat_map(|limits| &limits.gaps);
        let mut findings = gaps.map(|(Gap::Omitted(reason) | Gap::Unread(reason))| Note::UnreadQuota { order: order.clone(), reason: reason.clone() }).collect::<Self>();
        findings.extend((price.is_some() || limits.is_some()).then(|| (order.clone(), Offer { listing: price.map(Listing::from), limits, .. })));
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

// --- [HOSTS]

#[derive(Debug, Default, Serialize, schemars::JsonSchema)]
pub struct Machine {
    pub capacity: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested: Option<Demand>,
    pub offer: Offer,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<Observation<machines::Machine>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provision: Option<Provision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<Facts>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<Name, rollout::Service>,
}

impl Machine {
    fn accessed(self, declared: &machine::Machine, seen: Result<Access<Facts>, DeploymentError>, restarts: bool, state: &Snapshot) -> (Self, Findings) {
        let (address, mut findings) = (Address::from(&declared.id), Findings::default());
        let is_absent = |error: &&DeploymentError| error.only().and_then(ProviderError::refusal) == Some(zirbana_accounts::Refusal::Absent);
        let loss = seen.as_ref().err().filter(is_absent).filter(|_| state.work(&address).is_some());
        findings.extend(loss.map(|error| (address.clone(), ResourceObservation::lost(ObservedState::Unread(error.to_string())))));
        let Some(Access { instance: server, connection, provision }) = findings.settle(address.clone(), seen) else { return (self, findings) };
        let provision = provision.map(|provision| provision.or(restarts.then_some(Provision::Start)));
        let reviewed = provision.as_ref().copied().map_err(|error| error.causes().map(Cause::reason).join("; "));
        findings.extend(server.as_ref().map(|server| (address.clone(), servers::observation(declared, server, reviewed, state))));
        let provision = findings.settle(address.clone(), provision).flatten();
        let host = findings.settle(address.clone(), connection).flatten();
        let holds = |server: &Observation<machines::Machine>| server.observed.power == PowerState::Running && server.observed.lifecycle == Lifecycle::Persistent { local: LocalStorage::Temporary };
        let is_emptied = matches!(provision, Some(Provision::Resize | Provision::Start)) && server.as_ref().is_some_and(holds);
        findings.extend(is_emptied.then_some(Note::EmptiedDisk { machine: address }));
        (Self { server, provision, host, ..self }, findings)
    }
}

impl fmt::Display for Machine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { capacity, requested, offer, server, provision, host, services } = self;
        write!(f, "{capacity}")?;
        offer.facts().try_for_each(|fact| write!(f, ", {fact}"))?;
        server.iter().try_for_each(|server| write!(f, ", server {}, {}", server.identity.id, server.observed))?;
        provision.iter().try_for_each(|provision| write!(f, ", {provision}"))?;
        host.iter().try_for_each(|host| write!(f, ", {host}"))?;
        requested.iter().try_for_each(|requested| write!(f, "\n  carries {requested}"))?;
        services.iter().try_for_each(|(instance, change)| write!(f, "\n  service {instance} {change}"))
    }
}

#[derive(Clone, Copy)]
struct Host<'plan> {
    draft: &'plan Draft<'plan>,
    connectivity: &'plan Connectivity<'plan>,
    exchange: &'plan MessageExchange,
    id: &'plan Id<{ Kind::Machine }>,
    facts: &'plan Facts,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'project> Draft<'project> {
    pub(super) async fn survey(&self) -> (Inventory, BTreeMap<Name, Option<NonZero<u16>>>) {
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
        let (machines, disks, zones, hosted, networks, recorded) =
            tokio::join!(self.machine_offers(), self.disk_prices(), self.zones(), self.hosted_services(), topology.observe(), OptionFuture::from(looking),);
        let mut inventory = Inventory {
            machines,
            networks: environment.networks.clone(),
            overlay: self.mesh().map(ToString::to_string),
            failures: self.inventory.failures.clone(),
            missing: self.inventory.missing.clone(),
            ..Inventory::default()
        };
        [disks, zones, hosted].into_iter().for_each(|findings| inventory.record(findings));
        inventory.connectivity = networks.into_iter().filter_map(|(name, network)| Some((name, network.map_err(|error| inventory.record(error)).ok()?))).collect();
        let Some((state, recorded)) = state.zip(recorded) else { return (inventory, BTreeMap::new()) };
        let (hosts, majors, assets, filesystems, tunnels, clusters, (holdings, conflicts)) = recorded;

        let servers = hosts.iter().filter_map(|(machine, seen)| Some((machine.id.name(), seen.as_ref().ok()?.instance.as_ref()?))).collect();
        let (restarts, assets) = self.assets(assets, &servers, state).await;
        inventory.record(assets);
        for (declared, seen) in hosts {
            let name = declared.id.name();
            let (machine, findings) = inventory.machines.remove(name).unwrap_or_default().accessed(declared, seen, restarts.contains(&Some(name.clone())), state);
            inventory.machines.insert(name.clone(), machine);
            inventory.record(findings);
        }
        let shut_out = if self.is_whole() { inventory.shut_out(environment) } else { Findings::default() };

        let majors = majors.into_iter().map(|(instance, major)| {
            let (address, offer) = (instance.address(), inventory.offers.get(&instance.address()));
            let major = major.and_then(|major| match major.or_else(|| offer?.listing.as_ref()?.try_as_database_ref()?.default_major) {
                None if hosted::managed(instance).is_some() && offer.is_none_or(|offer| offer.unread.is_none()) =>
                    Err(DeploymentError::refused(instance.name(), "the provider listed no available PostgreSQL major")),
                major => Ok(major),
            });
            (instance.name().clone(), inventory.settle(address, major).flatten())
        });
        let majors = majors.collect();
        let login = |name: &Name| inventory.host(name).map(|host| &host.connection);
        let (guests, routes, (mesh, joined)) = tokio::join!(self.guest_disks(&inventory, state), topology.observations(&inventory.connectivity, login), self.declared_peers(&inventory, state));
        let filesystems = filesystems.into_iter().map(|(address, reviewed)| Ok::<_, DeploymentError>(Findings::of_filesystem(address.clone(), reviewed.map_err(|error| error.at(address))?))).collect();
        let (refused, routes): (Vec<_>, Vec<_>) = routes.into_iter().partition(|(_, part)| part.class == FailureClass::Refused);
        let findings = [shut_out, guests, routes.into_iter().collect(), Findings::read(refused), joined, filesystems, tunnels, clusters, conflicts.into_iter().collect()];
        findings.into_iter().for_each(|findings| inventory.record(findings));
        (Inventory { holdings, mesh, ..inventory }, majors)
    }

    pub(super) fn host_settings(&self, connectivity: Option<&Connectivity<'_>>, state: &Snapshot) -> Findings {
        let change = if self.is_whole() { Change::Set } else { Change::Open };
        let observed = self.environment.machines.iter().map(|machine| {
            let (name, runtime) = (machine.id.name(), Address::from(StepKind::Runtime(machine.id.name())));
            let Some((facts, settings)) = self.inventory.host(name).and_then(|facts| Some((facts, facts.settings.as_ref()?))) else {
                let is_published = || connectivity.is_some_and(|connectivity| connectivity.published(&machine.id) != Policy::NONE);
                let is_unread = state.has_profile(name) || state.rules_on(name).next().is_some() || state.record(&runtime).is_some() && (!machine.upkeep.is_empty() || is_published());
                let unread = || ResourceObservation::from(ObservedState::Unread("its upkeep configuration could not be read without an SSH connection".to_owned()));
                return Findings::from(is_unread.then(|| (runtime, unread())));
            };
            let policy = connectivity.map(|connectivity| connectivity.host_policy(machine, facts));
            let reviewed = policy.as_ref().filter(|_| !self.review.is_drift() && self.covers(&runtime));
            let refusals = reviewed.map_or_default(|policy| settings.refusals(&self.project, state, machine, facts, (change, policy)));
            let mut findings = refusals.into_iter().collect::<Findings>();
            findings.extend([(runtime, settings.observation(self, state, machine, facts, policy.as_ref()))]);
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

    // --- [CATALOG]

    fn offered(&self, address: &Address, answer: Result<Option<impl Into<Listing>>, DeploymentError>) -> Option<Offer> {
        let is_explained = |cause: &Cause| self.inventory.missing.iter().any(|missing| missing.explains(address, cause));
        match answer {
            Ok(listing) => Some(Offer { listing: Some(listing?.into()), .. }),
            Err(error) => (!error.causes().all(is_explained)).then(|| Offer { unread: Some(error.to_string()), .. }),
        }
    }

    async fn machine_offers(&self) -> BTreeMap<Name, Machine> {
        let (environment, at) = (self.environment, Timestamp::now());
        let is_offered = |machine: &&machine::Machine| !matches!(machine.origin, Origin::Existing(_));
        let orders = environment.machines.iter().filter(is_offered).map(|machine| (terms(machine, environment), machine)).collect::<BTreeMap<_, _>>();
        let offers = each(orders, self.run.parallel, async |(terms, machine)| (terms, self.accounts.machine_offer(machine, environment, at).await)).await;
        let offers = offers.into_iter().collect::<BTreeMap<_, _>>();
        let machines = environment.machines.iter().map(|machine| {
            let answer = Some(machine).filter(is_offered).and_then(|machine| offers.get(&terms(machine, environment)));
            let offer = answer.and_then(|answer| self.offered(&(&machine.id).into(), answer.clone())).unwrap_or_default();
            (machine.id.name().clone(), Machine { capacity: machine.capacity.to_string(), offer, ..Machine::default() })
        });
        machines.collect()
    }

    async fn disk_prices(&self) -> Findings {
        let disks = self.priced().into_iter().flat_map(|at| self.environment.disks.iter().map(move |disk| (disk, at)));
        let prices = each(disks, self.run.parallel, async |(disk, at)| (Address::from(&disk.id), self.accounts.asset_price(Asset::Disk(disk), self.environment, at).await));
        prices.await.into_iter().filter_map(|(address, price)| self.offered(&address, price).map(|offer| (address, offer))).collect()
    }

    async fn hosted_services(&self) -> Findings {
        let at = Timestamp::now();
        let hosted = self.intent.resources.instances.iter().filter_map(|instance| Some((instance, instance.hosting.provider()?)));
        let hosted = hosted.filter(|(instance, _)| self.concerns(&instance.address()));
        let read = each(hosted, self.run.parallel, async |(instance, offering)| {
            let (offer, buckets) = tokio::join!(self.accounts.database_offer(offering, instance.hosting.major(), at), self.buckets(offering, &instance.shares));
            let offer = self.offered(&instance.address(), offer).map(|offer| (instance.address(), offer));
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
                    Some(id) => Findings::read([(owner, ResourceObservation::absent(None, Some(id)))]),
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

    // --- [NETWORKS]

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
        let declared = dns::declared(environment).into_iter().filter(|(address, _)| self.concerns(address));
        let compared = declared.filter_map(|(address, (zone, origin))| {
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
            let tunnel = self.observe_tunnel(&address, state).await.map_err(|error| error.at(address.clone()))?;
            let compared = match &tunnel {
                Some(tunnel) => Some(self.compare_tunnel(state, &address, self.intent.routes.iter(), tunnel)),
                None => state.acquired(&address, &Origin::Create, None).ok().flatten().map(|object| ResourceObservation::absent(Some(&object), None)),
            };
            Ok::<_, DeploymentError>([Findings::read(compared.map(|compared| (address.clone(), compared))), (address, tunnel).into()].into_iter().collect::<Findings>())
        });
        read.await.into_iter().collect()
    }

    async fn declared_peers(&self, inventory: &Inventory, state: &Snapshot) -> (Option<DeclaredMesh>, Findings) {
        let (machines, mut findings) = (&inventory.machines, Findings::default());
        let interfaces = machines.values().filter_map(|machine| machine.host.as_ref()?.connectivity.0.as_ref().ok()).flatten();
        let used = interfaces.flat_map(|interface| interface.addresses.iter().map(network::Address::network)).collect_vec();
        let is_changed = |machine: &Id<{ Kind::Machine }>| self.is_whole() || self.review.machine().is_some_and(|cut| cut.machine == machine);
        let Some(mesh) = findings.settle(&self.environment.id, self.declared_mesh(state, used, is_changed)).flatten() else { return (None, findings) };
        let located = self.reported_hosts(inventory.into(), Some(state));
        let reached = self.environment.machines.iter().filter_map(|machine| {
            let connection = inventory.host(machine.id.name())?.connection.clone();
            Some((machine.id.clone(), (located.host(&(&machine.id).into())?.clone().underlay(), connection)))
        });
        let observed = self.operator.observe_mesh(&mesh, &reached.collect(), state).await;
        let (states, notes) = findings.settle(Address::from(Segment::Mesh(mesh.id)), observed).unwrap_or_default();
        findings.extend([Findings::read(states.into_iter().map(|(address, state)| (address, ResourceObservation::from(state))))]);
        findings.extend(notes);
        (Some(mesh), findings)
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

    async fn guest_disks(&self, inventory: &Inventory, state: &Snapshot) -> Findings {
        let filesystems = self.environment.disks.iter().filter(|disk| !disk.detached).filter_map(|disk| {
            let (address, filesystem) = (Address::from(&disk.id), disk.filesystem?);
            let asset = inventory.assets.get(&address)?.as_ref()?;
            let machine = inventory.machines.get(disk.on.name())?;
            Some((address, filesystem, asset, machine.host.as_ref()?, machine.server.as_ref()?))
        });
        let observed = each(filesystems, self.run.parallel, async |(address, filesystem, asset, host, server)| {
            let observing = async {
                let Some(guest) = storage::filesystems::GuestDisk::of(&address, asset, server)? else { return Ok(ObservedState::Differs(NEBTreeSet::new("mount".to_owned())).into()) };
                guest.observe(self, &host.connection.clone().into(), filesystem, state).await
            };
            (address.child(Segment::Filesystem), observing.await)
        });
        Findings::read(observed.await)
    }

    // --- [COMPUTE]

    async fn clusters(&self, state: &Snapshot) -> Findings {
        let clusters = self.environment.clusters.iter().map(|cluster| (Address::from(&cluster.id), cluster)).filter(|(address, _)| self.concerns(address));
        let read = each(clusters, self.run.parallel, async |(address, cluster)| {
            let (observation, contents) = self.observe_cluster(cluster, state).await.map_err(|error| error.at(address.clone()))?;
            let lost = contents.iter().flat_map(|contents| &contents.lost).map(|(volume, reason)| (volume.clone(), ResourceObservation::lost(ObservedState::Unread(reason.clone()))));
            let read = Findings::read(lost.chain([(address.clone(), observation)]));
            Ok::<_, DeploymentError>([read, contents.map(|contents| (address, contents)).into()].into_iter().collect::<Findings>())
        });
        read.await.into_iter().collect()
    }

    async fn observe_machine(&self, machine: &machine::Machine, state: &Snapshot) -> Result<Access<Facts>, DeploymentError> {
        let Access { instance, connection, provision } = self.access(machine, state).await?;
        let reached = async {
            let Some(connection) = connection? else { return Ok(None) };
            let is_host = self.environment.builds.reserves(machine) || self.intent.entrances.contains(&machine.id);
            let is_used = is_host || self.intent.places().any(|(workload, places)| workload.kind() != Kind::Daemon && places.machines().any(|on| *on == machine.id));
            let is_prepared = state.outputs::<Runtime>(&StepKind::Runtime(machine.id.name()).into()).is_some_and(Option::is_some);
            let workloads = (is_used || is_prepared).then(|| gpu_workloads(&self.project, &self.intent, &machine.id));
            let settings = (!self.review.restores()).then(|| HostSettings::read(self, &connection, machine, state));
            let (observed, settings) = tokio::join!(Box::pin(self.observe_host(connection.clone(), workloads.as_ref())), OptionFuture::from(settings));
            let facts = observed?;
            if self.environment.maintenance.is_some()
                && let Ok(distribution) = &facts.machine.distribution.0
                && !zirbana_maintenance::supports(distribution)
            {
                return Err(servers::unsupported(machine, format!("security updates are unavailable on {distribution}")));
            }
            if let Some(refusal) = facts.engine_refusal() {
                return Err(servers::unsupported(machine, refusal));
            }
            Ok(Some(Facts { settings, ..facts }))
        };
        Ok(Access { instance, connection: reached.await, provision })
    }

    fn reached_hosts<'plan>(&'plan self, connectivity: &'plan Connectivity<'plan>, exchange: &'plan MessageExchange) -> impl Iterator<Item = Host<'plan>> {
        self.environment.machines.iter().filter_map(move |machine| Some(Host { draft: self, connectivity, exchange, id: &machine.id, facts: self.inventory.host(machine.id.name())? }))
    }
}

impl Cause {
    pub(crate) fn part(&self) -> Option<Address> { Some(self.site()?.subject).filter(|address| !matches!(address.root(), Segment::Backend | Segment::Environment(_))) }

    fn repeats(&self, known: &Self) -> bool {
        let is_within = match (known.site(), self.site()) {
            (Some(known), Some(site)) => known.subject.contains(&site.subject),
            (known, site) => known == site,
        };
        is_within && known.reason().to_string() == self.reason().to_string()
    }
}

impl Planner<'_> {
    fn priced(&self) -> Option<Timestamp> { (!self.review.restores() && !self.review.is_drift()).then(Timestamp::now) }
}

pub(crate) fn gpu_workloads(project: &Project, intent: &Intent, machine: &Id<{ Kind::Machine }>) -> BTreeMap<String, NonZero<u16>> {
    let here = intent.processes.iter().filter(|run| run.on.machines().any(|on| on == machine));
    gpu_requests(project, here.map(|run| (run, run.on.copies.per_target())))
}

pub(crate) fn unread(subject: impl Into<Site>, reason: impl fmt::Display) -> DeploymentError { DeploymentError::reported(FailureClass::Unavailable, reason.to_string()).at(subject) }
