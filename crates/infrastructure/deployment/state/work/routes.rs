use core::borrow::Borrow;
use core::fmt;
use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretSlice};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use zirbana::errors::grouped;
use zirbana::names::Hostname;
use zirbana::provider::{DnsZone, cloudflare};
use zirbana::quantities::Duration;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Origin, ResourceOptions, Rewrite, Rewriter, Segment};
use zirbana::route::{self, Acme, Addressed, Ingress, Route, Visibility};
use zirbana_kubernetes::routes::Listener;
use zirbana_kubernetes::traffic::Origin::{Adopted, Created};
use zirbana_kubernetes::traffic::Traffic;
use zirbana_monitoring::contact::Contact;
use zirbana_provisioning::outputs::Secret;
use zirbana_provisioning::procedure::Stage;
use zirbana_reverse_proxy::traefik::{self, RouteState};
use zirbana_state::records::Revision;
use zirbana_state::{Holder, StateFailure};

use super::workloads::Container;
use super::{Infrastructure, Rewrite, stored};
use crate::definition::disclosure::{Disclose, Disclosure};
use crate::state::replicas::after;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ENTRANCES]

#[stored]
pub struct Tunnel {
    pub origin: Origin,
}

#[stored]
pub struct Proxy {
    pub addresses: Vec<IpAddr> = Vec::new(),
    pub certificates: Option<Acme> = None,
    pub trusted_proxies: Vec<IpNet> = Vec::new(),
}

impl Proxy {
    pub(crate) fn new(Ingress { entrances, certificates, trusted_proxies, .. }: &Ingress, machine: &Id<{ Kind::Machine }>) -> Self {
        let translated = entrances.iter().filter_map(route::Entrance::try_as_translated_ref).filter(|translation| translation.machine == *machine);
        Self { addresses: translated.flat_map(|translation| &translation.addresses).copied().collect(), certificates: certificates.clone(), trusted_proxies: trusted_proxies.clone() }
    }
}

#[stored(Default, schemars::JsonSchema)]
pub struct Exposure {
    pub public: BTreeSet<IpAddr>,
    pub private: BTreeSet<IpAddr>,
}

impl Exposure {
    pub(crate) const fn addresses(&self, visibility: Visibility) -> &BTreeSet<IpAddr> {
        match visibility {
            Visibility::Public => &self.public,
            Visibility::Private => &self.private,
        }
    }
}

#[stored(Default, schemars::JsonSchema)]
pub struct Entrance {
    pub exposure: Exposure,
    pub hostnames: BTreeSet<String>,
    pub connections: Option<OpenConnections>,
    pub unconnected: BTreeSet<Address> = BTreeSet::new(),
    pub withdrawal: Option<Withdrawal>,
    #[schemars(skip)]
    pub ordered: Option<Secret>,
}

impl Entrance {
    pub fn occupancy(&self, now: Timestamp) -> Option<Occupancy> {
        let withdrawal = self.withdrawal.as_ref()?;
        let Some((forgotten, ends)) = withdrawal.cached_until.zip(withdrawal.ends()) else { return Some(Occupancy::Published) };
        let counted = self.connections.filter(|open| open.at >= forgotten);
        match counted {
            _ if now < forgotten => Some(Occupancy::Cached { until: forgotten }),
            Some(OpenConnections { count: 0, .. }) => None,
            _ => (now < ends).then_some(Occupancy::Connected { until: ends }),
        }
    }
}

impl Disclose for BTreeMap<Address, Entrance> {
    fn disclosed(self) -> Self {
        let disclosed = |entrance| Entrance { ordered: None, ..Rewrite::<Infrastructure>::rewritten(entrance, &mut Disclosure) };
        self.into_iter().map(|(address, entrance)| (address, disclosed(entrance))).collect()
    }
}

#[stored(Copy, schemars::JsonSchema, derive_more::Display)]
#[display("{count} connections were open at {at}")]
pub struct OpenConnections {
    pub count: u64,
    #[schemars(with = "String")]
    pub at: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Occupancy {
    #[display("visitors are still led to its entrance")]
    Published,
    #[display("resolvers can still lead visitors to its entrance until {until}")]
    Cached { until: Timestamp },
    #[display("visitors at its entrance have until {until} to finish")]
    Connected { until: Timestamp },
}

#[stored(schemars::JsonSchema)]
pub struct Withdrawal {
    pub cause: WithdrawalCause,
    #[schemars(with = "String")]
    pub at: Timestamp,
    #[schemars(with = "Option<String>")]
    pub cached_until: Option<Timestamp>,
    pub backends: BTreeSet<String>,
    pub drain: Option<Duration>,
    pub connectors: BTreeMap<Address, ConnectorStage>,
}

impl Withdrawal {
    pub fn new(state: &Snapshot, machine: &Id<{ Kind::Machine }>, cause: WithdrawalCause, at: Timestamp) -> Self {
        let (workloads, backends): (Vec<_>, Vec<_>) = state.carried(machine).map(|(workload, publication)| (workload, publication.routed().cloned())).unzip();
        let drain = workloads.iter().filter_map(|workload| state.drain(workload)).max();
        Self { cause, at, cached_until: None, backends: backends.into_iter().flatten().collect(), drain, connectors: BTreeMap::new() }
    }

    pub fn is_over<Location: Ord, Subject>(&self, seen: Option<&Contact<Location, Subject>>) -> bool {
        match seen {
            Some(Contact::Reachable { at, .. }) => at.0 > self.at,
            Some(Contact::Silent { .. }) => false,
            Some(Contact::Unknown { .. }) | None => !matches!(self.cause, WithdrawalCause::Unreached { .. }),
        }
    }

    pub(crate) fn covers(&self, later: &Self) -> bool { self.backends.is_superset(&later.backends) }
    pub(crate) fn joined(self, later: &Self) -> Self { Self { backends: &self.backends | &later.backends, drain: self.drain.max(later.drain), ..self } }

    fn ends(&self) -> Option<Timestamp> { self.cached_until.map(|forgotten| after(forgotten, self.drain)) }
}

#[stored(Copy, schemars::JsonSchema)]
pub enum ConnectorStage {
    Renewing,
    Ended,
}

#[stored(schemars::JsonSchema, derive_more::Display)]
#[serde(tag = "kind")]
pub enum WithdrawalCause {
    #[display("its machine is lost")]
    Lost,
    #[display("its proxy does not serve: {evidence}")]
    Unserving { evidence: String },
    #[display("visitors do not reach it: {evidence}")]
    Unreached { evidence: String },
    #[display("its machine leaves service")]
    Leaving,
    #[display("`ingress` no longer names its machine")]
    Undeclared,
    #[display("taken out {holder}")]
    Requested { holder: Holder },
}

impl WithdrawalCause {
    pub(crate) const fn is_observed(&self) -> bool { matches!(self, Self::Unserving { .. } | Self::Unreached { .. }) }
}

// --- [PUBLICATIONS]

#[stored(Default)]
pub struct Routes {
    pub hostnames: BTreeMap<Hostname, Vec<Route>> = BTreeMap::new(),
}

impl Routes {
    pub(crate) const fn is_empty(&self) -> bool { self.hostnames.is_empty() }

    pub(crate) fn is_same_without_edges(&self, other: &Self) -> bool {
        let direct = |route: &Route| Route { exposure: route.tunnel().map_or_else(|| route.exposure.clone(), |_| route::Exposure::Public), ..route.clone() };
        let [own, others] = [self, other].map(|routes| routes.hostnames.values().map(|routes| routes.iter().map(direct).collect::<Vec<_>>()).collect::<Vec<_>>());
        self.hostnames.keys().eq(other.hostnames.keys()) && own == others
    }
}

impl<Routed: Borrow<Addressed>> From<&[Routed]> for Routes {
    fn from(routes: &[Routed]) -> Self {
        let named = routes.iter().map(Borrow::<Addressed>::borrow);
        Self { hostnames: grouped(named.map(|Addressed { hostname, route, .. }| (hostname.clone(), [Route { options: ResourceOptions::default(), ..route.clone() }]))) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, SerializeDisplay, DeserializeFromStr, Rewrite)]
pub enum Carrier {
    Entrance(Id<{ Kind::Machine }>),
    ServiceProxy(Id<{ Kind::Machine }>),
}

impl Carrier {
    pub const fn machine(&self) -> &Id<{ Kind::Machine }> {
        match self {
            Self::Entrance(machine) | Self::ServiceProxy(machine) => machine,
        }
    }

    pub fn place(&self) -> ComputeTarget { self.machine().clone().into() }

    pub(crate) const fn is_entrance(&self) -> bool { matches!(self, Self::Entrance(_)) }
}

zirbana::references! {
    Carrier as "a proxy that carries routes, such as `machine:web/ingress`" {
        [Machine(machine) / Ingress] = { Carrier::Entrance(machine) }
        [Machine(machine) / Services] = { Carrier::ServiceProxy(machine) }
    }
}

#[stored]
pub struct Version {
    pub weight: NonZero<u32>,
    pub backends: BTreeMap<String, ComputeTarget> = BTreeMap::new(),
    pub routes: Routes,
}

#[stored]
pub struct Publication {
    pub file: String,
    #[serde_as(as = "Vec<(_, _)>")]
    pub split: BTreeMap<Revision, Version> = BTreeMap::new(),
    #[serde_as(as = "Option<Vec<(_, _)>>")]
    pub former: Option<BTreeMap<Revision, Version>> = None,
    pub routes: RouteState<Carrier>,
    pub clusters: RouteState<Id<{ Kind::Cluster }>, Traffic>,
}

impl Publication {
    pub fn hostnames(&self) -> impl Iterator<Item = &Hostname> { self.serving().flat_map(|version| version.routes.hostnames.keys()) }

    pub(crate) fn new(file: String) -> Self { Self { file, split: BTreeMap::new(), former: None, routes: RouteState::default(), clusters: RouteState::default() } }

    pub(crate) fn serving(&self) -> impl Iterator<Item = &Version> { self.former.as_ref().filter(|_| self.is_switching()).unwrap_or(&self.split).values() }
    pub(crate) const fn is_switching(&self) -> bool { self.routes.is_switching() || self.clusters.is_switching() }
    pub(crate) fn is_empty(&self) -> bool { !self.is_switching() && self.carriers().next().is_none() && self.clusters.serving.values().all(Traffic::is_empty) }
    pub(crate) fn knows(&self, carrier: &Carrier) -> bool { self.routes.serving.contains_key(carrier) }
    pub(crate) fn is_entered(&self) -> bool { self.carriers().any(Carrier::is_entrance) }
    pub(crate) fn is_routed(&self) -> bool { iter::chain(&self.split, self.former.iter().flatten()).any(|(_, version)| !version.routes.is_empty()) }
    pub(crate) fn is_answered_by(&self, carrier: &Carrier) -> bool { self.carriers().any(|serving| serving == carrier) }
    pub(crate) fn lacks(&self, carrier: &Carrier, exposure: &Exposure) -> bool { !self.is_answered_by(carrier) && self.led().any(|led| exposure.refusal(led).is_none()) }
    pub(crate) fn backends(&self) -> impl Iterator<Item = (&String, &ComputeTarget)> { iter::chain(&self.split, self.former.iter().flatten()).flat_map(|(_, version)| &version.backends) }
    pub(crate) fn runs_on(&self, place: &ComputeTarget) -> bool { self.backends().any(|(_, on)| on == place) }

    pub(crate) fn names(&self) -> BTreeMap<Id<{ Kind::Cluster }>, Names> {
        self.clusters.serving.iter().filter(|(_, traffic)| !traffic.is_empty()).map(|(cluster, traffic)| (cluster.clone(), traffic.into())).collect()
    }

    pub(crate) fn without(self, carrier: &Carrier) -> Self { Self { routes: self.routes.filter(|known| known != carrier), ..self } }
    pub(crate) fn settled(self) -> Self { if self.is_switching() { self } else { Self { former: None, routes: self.routes.settled(), clusters: self.clusters.settled(), ..self } } }
    pub(crate) fn returned(self) -> Self { Self { split: self.former.unwrap_or(self.split), former: None, routes: self.routes.abandoned(), clusters: self.clusters.abandoned(), ..self } }
    pub(crate) fn label(Revision { at, id }: Revision) -> String { format!("{id}_{}", at.as_microsecond()) }

    pub(crate) fn revision(label: &str) -> Option<Revision> {
        let (id, micros) = label.split_once('_')?;
        Some(Revision { at: Timestamp::from_microsecond(micros.parse().ok()?).ok()?, id: id.parse().ok()? })
    }

    fn carriers(&self) -> impl Iterator<Item = &Carrier> { self.routes.serving.iter().filter(|(_, routes)| !routes.is_empty()).map(|(carrier, _)| carrier) }
    fn fronted(&self) -> impl Iterator<Item = &Id<{ Kind::Machine }>> { self.carriers().filter(|carrier| !carrier.is_entrance()).map(Carrier::machine) }

    fn routed(&self) -> impl Iterator<Item = &String> {
        let unsettled = self.former.iter().filter(|_| self.is_switching()).flatten();
        iter::chain(&self.split, unsettled).flat_map(|(_, version)| version.backends.keys())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Names {
    pub listeners: BTreeSet<Listener>,
    pub created: BTreeMap<String, NonZero<u16>>,
    pub adopted: BTreeSet<String>,
}

impl From<&Traffic> for Names {
    fn from(Traffic { routes, services }: &Traffic) -> Self {
        let (created, adopted) = services.iter().partition_map(|(name, service)| match &service.origin {
            Created { port } => Either::Left((name.clone(), *port)),
            Adopted { .. } => Either::Right(name.clone()),
        });
        Self { listeners: routes.values().map(|route| route.listener.clone()).collect(), created, adopted }
    }
}

// --- [NAMES]

#[stored]
pub struct Announcement {
    pub zone: Address,
    pub visibility: Visibility,
    pub destination: Option<Destination> = None,
}

impl Announcement {
    pub(crate) fn new(Addressed { zone, route, .. }: &Addressed, ingress: Option<&Ingress>) -> Self {
        let entered = |Ingress { entrances, ttl, .. }: &Ingress| Destination::Entrances { entrances: entrances.clone(), ttl: *ttl };
        Self { zone: zone.id().into(), visibility: route.visibility(), destination: route.tunnel().cloned().map(Destination::Tunnel).or_else(|| ingress.map(entered)) }
    }

    pub(crate) fn withdrawal(known: &HostnameRecords) -> Self { Self { zone: known.declared.id().into(), visibility: known.visibility, .. } }
}

#[stored]
pub enum Destination {
    Tunnel(cloudflare::Tunnel),
    Entrances { entrances: NEVec<route::Entrance>, ttl: Option<NonZero<u32>> },
}

#[stored]
pub struct HostnameRecords {
    pub declared: Box<DnsZone>,
    pub visibility: Visibility,
    pub is_moving: bool = false,
    pub publication: zirbana_dns::Publication,
}

impl HostnameRecords {
    pub(super) fn stage(&self) -> &'static str { (&self.publication.stage).into() }
}

impl Stage<Infrastructure> for HostnameRecords {}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PUBLICATIONS]

zirbana::Rewrite! {
    Infrastructure:
    Traffic,
    zirbana_reverse_proxy::traefik::Routes,
}

impl<K: Ord + fmt::Display + Rewrite<Infrastructure>, R: Rewrite<Infrastructure>> Rewrite<Infrastructure> for RouteState<K, R> {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self {
        let [serving, next, former] = [self.serving, self.next, self.former].map(|side| Rewrite::<Infrastructure>::rewritten(side, rewriter));
        Self { serving, next, former }
    }
}

impl Snapshot {
    pub(crate) fn publication(&self, workload: &Address) -> Option<&Publication> { self.publications.get(&workload.child(Segment::Ingress)) }
    pub(crate) fn published(&self) -> impl Iterator<Item = (Address, &Publication)> { self.publications.iter().filter_map(|(address, publication)| Some((address.parent()?, publication))) }

    pub(crate) fn led_into(&self, cluster: &Id<{ Kind::Cluster }>) -> impl Iterator<Item = (Address, &Publication)> {
        self.published().filter(move |(_, publication)| publication.clusters.serving.contains_key(cluster))
    }

    pub(crate) fn led(&self) -> impl Iterator<Item = &Hostname> { self.publications.values().flat_map(Publication::hostnames) }
    pub(crate) fn leads(&self, host: &Hostname) -> bool { self.led().any(|led| led == host) }

    pub(crate) fn backends(&self) -> BTreeMap<ComputeTarget, BTreeSet<String>> {
        grouped(self.publications.values().flat_map(Publication::backends).map(|(identity, place)| (place.clone(), [identity.clone()])))
    }

    pub(crate) fn routed(&self, at: Timestamp) -> BTreeSet<&str> {
        let withdrawn = self.entered().filter(|(machine, _)| !self.target(machine.name()).is_proven_off).filter_map(|(_, entrance)| entrance.withdrawal.as_ref());
        let withdrawn = withdrawn.filter(|withdrawal| withdrawal.cached_until.is_none_or(|until| at < until)).flat_map(|withdrawal| &withdrawal.backends);
        self.publications.values().flat_map(Publication::routed).chain(withdrawn).map(String::as_str).collect()
    }
}

impl Claim {
    pub(crate) async fn record_publications(&self, publications: &BTreeMap<Address, Publication>) -> Result<(), StateFailure> {
        let recording = self.update(|state| {
            let recorded = publications.iter().map(|(workload, publication)| (workload.child(Segment::Ingress), workload, publication));
            let (left, serving): (Vec<_>, Vec<_>) = recorded.partition(|(.., publication)| publication.is_empty());
            let now = Timestamp::now();
            let draining = left.into_iter().filter_map(|(address, workload, _)| state.publications.remove(&address).map(|_| (address, after(now, state.drain(workload))))).collect::<Vec<_>>();
            state.draining.extend(draining);
            for (address, _, publication) in serving {
                state.draining.remove(&address);
                state.publications.insert(address, publication.clone());
            }
        });
        recording.await
    }

    pub(crate) async fn leave_out<'subjects>(&self, workloads: impl IntoIterator<Item = &'subjects Address>, carrier: &Carrier) -> Result<(), StateFailure> {
        let leaving = self.update(|state| {
            for address in workloads.into_iter().map(|workload| workload.child(Segment::Ingress)) {
                let left = state.publications.remove(&address).map(|publication| publication.without(carrier));
                state.publications.extend(left.filter(|publication| !publication.is_empty()).map(|publication| (address, publication)));
            }
        });
        leaving.await
    }
}

// --- [CALLERS]

impl Snapshot {
    pub(crate) fn fronting(&self, process: &Address) -> BTreeMap<Id<{ Kind::Machine }>, NonZero<u16>> {
        let members = self.services.instances.values().flat_map(|held| &held.members);
        let fronts = members.filter_map(|(location, member)| Some((location.machine()?, *member.fronts.get(process)?)));
        fronts.filter(|(machine, _)| self.target(machine.name()).retains_work()).map(|(machine, port)| (machine.clone(), port)).collect()
    }

    pub(crate) fn recorded_routes(&self, carrier: &Carrier) -> impl Iterator<Item = (&str, &traefik::Routes)> {
        self.publications.values().filter_map(move |publication| Some((publication.file.as_str(), publication.routes.serving.get(carrier).filter(|routes| !routes.is_empty())?)))
    }

    pub(crate) fn lacks_fronts(&self, process: &Address) -> bool {
        let (publication, fronting) = (self.publication(process), self.fronting(process));
        !publication.into_iter().flat_map(Publication::fronted).eq(fronting.keys()) && (publication.is_some() || self.replicas_of(process).serving().next().is_some())
    }
}

// --- [ENTRANCES]

impl Snapshot {
    pub fn lacking(&self, machine: &Id<{ Kind::Machine }>) -> BTreeSet<Address> {
        let (carrier, exposure) = (Carrier::Entrance(machine.clone()), self.exposure());
        let is_serving = self.serving_machines().any(|serving| serving == *machine);
        self.published().filter(|(_, publication)| is_serving && publication.lacks(&carrier, &exposure)).map(|(workload, _)| workload).collect()
    }

    pub fn is_only_entrance(&self, machine: &Id<{ Kind::Machine }>) -> bool {
        let others = self.serving_machines().filter(|other| other != machine).map(Carrier::Entrance).collect::<Vec<_>>();
        let shows = |(cluster, traffic): (&Id<{ Kind::Cluster }>, &Traffic)| {
            self.gateway(cluster).is_some_and(|gateway| !(traffic.routes.is_empty() || gateway.exposure.public.is_empty() && gateway.hostnames.is_empty()))
        };
        let is_direct = |publication: &Publication| !publication.split.values().flat_map(|version| version.routes.led()).any(|led| !led.is_direct());
        let is_elsewhere = |publication: &Publication| others.iter().any(|other| publication.is_answered_by(other)) || (publication.clusters.serving.iter().any(shows) && is_direct(publication));
        self.entrance(machine).is_some() && self.carried(machine).any(|(_, publication)| !is_elsewhere(publication))
    }

    pub fn drain_left(&self, machine: &Id<{ Kind::Machine }>, now: Timestamp) -> core::time::Duration {
        let carried = self.carried(machine).map(|(workload, _)| after(now, self.drain(&workload)));
        let withdrawn = self.withdrawal(machine).and_then(Withdrawal::ends);
        let until = self.draining.values().copied().chain(carried).chain(withdrawn).max();
        until.and_then(|until| until.duration_since(now).try_into().ok()).unwrap_or_default()
    }

    pub(crate) fn entrance(&self, machine: &Id<{ Kind::Machine }>) -> Option<&Entrance> { self.entrances.get(&Address::from(machine).child(Segment::Ingress)) }
    pub(crate) fn withdrawal(&self, machine: &Id<{ Kind::Machine }>) -> Option<&Withdrawal> { self.entrance(machine)?.withdrawal.as_ref() }
    pub(crate) fn gateway(&self, cluster: &Id<{ Kind::Cluster }>) -> Option<&Entrance> { self.entrances.get(&Address::from(cluster).child(Segment::Ingress)) }
    pub(crate) fn ordered_at(&self, machine: &Id<{ Kind::Machine }>) -> Option<SecretSlice<u8>> { Some(self.entrance(machine)?.ordered.as_ref()?.expose_secret().as_bytes().to_vec().into()) }

    pub(crate) fn entered(&self) -> impl Iterator<Item = (Id<{ Kind::Machine }>, &Entrance)> {
        self.entrances.iter().filter_map(|(address, entrance)| Some((Id::try_from(&address.parent()?).ok()?, entrance)))
    }

    pub(crate) fn exposure(&self) -> Exposure { self.serving().map(|(_, entrance)| &entrance.exposure).collect() }

    pub(crate) fn serving(&self) -> impl Iterator<Item = (Id<{ Kind::Machine }>, &Entrance)> {
        self.entered().filter(|(machine, entrance)| entrance.withdrawal.is_none() && self.target(machine.name()).retains_work())
    }

    pub(crate) fn serving_machines(&self) -> impl Iterator<Item = Id<{ Kind::Machine }>> { self.serving().map(|(machine, _)| machine) }
    pub(crate) fn withdrawn(&self) -> impl Iterator<Item = (Id<{ Kind::Machine }>, &Withdrawal)> { self.entered().filter_map(|(machine, entrance)| Some((machine, entrance.withdrawal.as_ref()?))) }
    pub(crate) fn incomplete(&self) -> BTreeSet<Address> { self.serving_machines().flat_map(|machine| self.lacking(&machine)).collect() }

    pub(crate) fn may_return(&self, machine: &Id<{ Kind::Machine }>) -> bool {
        self.withdrawal(machine).is_some_and(|withdrawal| !matches!(withdrawal.cause, WithdrawalCause::Requested { .. })) && self.target(machine.name()).is_open_to_visitors()
    }

    pub(crate) fn carried(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (Address, &Publication)> {
        let carrier = Carrier::Entrance(machine.clone());
        let is_carried = move |publication: &Publication| publication.is_answered_by(&carrier) || publication.routes.next.get(&carrier).is_some_and(|routes| !routes.is_empty());
        self.published().filter(move |(_, publication)| is_carried(publication))
    }

    pub(crate) fn own_addresses(&self, machine: &Id<{ Kind::Machine }>) -> BTreeSet<IpAddr> {
        let others = self.serving().filter(|(other, _)| other != machine).map(|(_, entrance)| &entrance.exposure);
        let shared = others.flat_map(|Exposure { public, private }| iter::chain(public, private)).collect::<BTreeSet<_>>();
        let own = self.entrance(machine).into_iter().flat_map(|Entrance { exposure: Exposure { public, private }, .. }| iter::chain(public, private));
        own.filter(|address| !shared.contains(address)).copied().collect()
    }

    pub(crate) fn is_occupied(&self, machine: &Id<{ Kind::Machine }>) -> bool {
        let place = machine.clone().into();
        self.entrance(machine).is_some() || self.publications.values().any(|publication| publication.runs_on(&place))
    }

    fn drain(&self, workload: &Address) -> Option<Duration> {
        let copies = self.replicas_of(workload).members.values().map(|member| member.drain);
        copies.chain(self.work_of::<Container>(workload).map(|container| container.declared.keep.drains_within())).max()
    }
}

impl Claim {
    pub(crate) async fn record_entrance(&self, machine: &Id<{ Kind::Machine }>, change: impl FnOnce(Option<Entrance>) -> Option<Entrance>) -> Result<(), StateFailure> {
        let recording = self.update(|state| {
            let address = Address::from(machine).child(Segment::Ingress);
            let entrance = change(state.entrances.remove(&address));
            state.entrances.extend(entrance.map(|entrance| (address, entrance)));
        });
        recording.await
    }
}
