use core::borrow::Borrow;
use core::net::IpAddr;
use core::num::NonZero;
use core::str::FromStr;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretSlice};
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay, serde_as};
use zirbana::errors::{InvalidValue, grouped};
use zirbana::names::{Hostname, Name};
use zirbana::provider::DnsZone;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Origin, ResourceOptions, Rewrite, Rewriter, Segment};
use zirbana::route::{self, Acme, Addressed, Edge, Ingress, Route, Visibility};
use zirbana_dns::Stage;
use zirbana_kubernetes::traffic::Traffic;
use zirbana_monitoring::contact::Contact;
use zirbana_reverse_proxy::traefik::{Change, RouteState};
use zirbana_state::records::Revision;
use zirbana_state::{Holder, StateFailure};

use super::workloads::Container;
use super::{Infrastructure, Resource, Rewrite, Staged};
use crate::network::connectivity::names::Names;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [TUNNELS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Tunnel {
    pub origin: Origin,
}

// --- [ENTRANCES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Proxy {
    pub addresses: Vec<IpAddr>,
    pub certificates: Option<Acme>,
    pub trusted_proxies: Vec<IpNet>,
}

impl Proxy {
    pub(crate) fn new(Ingress { entrances, certificates, trusted_proxies, .. }: &Ingress, machine: &Id<{ Kind::Machine }>) -> Self {
        let translated = entrances.iter().filter_map(route::Entrance::try_as_translated_ref).filter(|translation| translation.machine == *machine);
        Self { addresses: translated.flat_map(|translation| &translation.addresses).copied().collect(), certificates: certificates.clone(), trusted_proxies: trusted_proxies.clone() }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Entrance {
    pub exposure: Exposure,
    pub hostnames: BTreeSet<String>,
    pub connections: Option<OpenConnections>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unconnected: BTreeSet<Address>,
    pub withdrawal: Option<Withdrawal>,
}

impl Entrance {
    #[must_use]
    pub fn occupancy(&self, now: Timestamp) -> Option<Occupancy> {
        let Withdrawal { cached_until, drain, .. } = self.withdrawal.as_ref()?;
        let Some(forgotten) = *cached_until else { return Some(Occupancy::Published) };
        let ends = after(forgotten, *drain);
        let counted = self.connections.filter(|open| open.at >= forgotten);
        match counted {
            _ if now < forgotten => Some(Occupancy::Cached { until: forgotten }),
            Some(OpenConnections { count: 0, .. }) => None,
            _ => (now < ends).then_some(Occupancy::Connected { until: ends }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[display("{count} connections were open at {at}")]
pub struct OpenConnections {
    pub count: u64,
    #[schemars(with = "String")]
    pub at: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Occupancy {
    Published,
    Cached { until: Timestamp },
    Connected { until: Timestamp },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum ConnectorStage {
    Renewing,
    Ended,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display, Rewrite)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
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

impl Withdrawal {
    #[must_use]
    pub fn new(state: &Snapshot, machine: &Id<{ Kind::Machine }>, cause: WithdrawalCause, at: Timestamp) -> Self {
        let (workloads, backends): (Vec<_>, Vec<_>) = state.carried(machine).map(|(workload, publication)| (workload, publication.routed().cloned())).unzip();
        let drain = workloads.iter().filter_map(|workload| state.drain(workload)).max();
        Self { cause, at, cached_until: None, backends: backends.into_iter().flatten().collect(), drain, connectors: BTreeMap::new() }
    }

    #[must_use]
    pub(crate) fn joined(self, later: &Self) -> Self { Self { backends: &self.backends | &later.backends, drain: self.drain.max(later.drain), ..self } }

    pub(crate) fn covers(&self, later: &Self) -> bool { self.backends.is_superset(&later.backends) }

    #[must_use]
    pub fn is_over<Location: Ord, Subject>(&self, seen: Option<&Contact<Location, Subject>>) -> bool {
        match seen {
            Some(Contact::Reachable { at, .. }) => at.0 > self.at,
            Some(Contact::Silent { .. }) => false,
            Some(Contact::Unknown { .. }) | None => !matches!(self.cause, WithdrawalCause::Unreached { .. }),
        }
    }

    fn is_cached(&self, at: Timestamp) -> bool { self.cached_until.is_none_or(|until| at < until) }

    fn ends(&self) -> Option<Timestamp> { self.cached_until.map(|forgotten| after(forgotten, self.drain)) }
}

// --- [ROUTES]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Routes {
    pub hostnames: BTreeMap<Hostname, Vec<Route>>,
    pub edges: BTreeMap<Hostname, Edge>,
}

impl<Routed: Borrow<Addressed>> From<&[Routed]> for Routes {
    fn from(routes: &[Routed]) -> Self {
        let routes = routes.iter().map(Borrow::<Addressed>::borrow);
        let named = routes.clone().map(|Addressed { hostname, route, .. }| (hostname.clone(), [Route { options: ResourceOptions::default(), edge: None, ..route.clone() }]));
        let edges = routes.filter_map(|Addressed { hostname, route, .. }| Some((hostname.clone(), route.edge.clone()?)));
        Self { hostnames: grouped(named), edges: edges.collect() }
    }
}

impl Routes {
    pub(crate) const fn is_empty(&self) -> bool { self.hostnames.is_empty() }
}

// --- [PUBLICATIONS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, SerializeDisplay, DeserializeFromStr, derive_more::Display, Rewrite)]
pub enum Carrier {
    #[display("{_0}/{}", Kind::Ingress)]
    Entrance(Id<{ Kind::Machine }>),
    #[display("{_0}/{}", Kind::Services)]
    ServiceProxy(Id<{ Kind::Machine }>),
}

impl FromStr for Carrier {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let address = text.parse::<Address>()?;
        let machine = address.parent().and_then(|parent| Id::try_from(&parent).ok());
        match (machine, address.kind()) {
            (Some(machine), Kind::Ingress) => Ok(Self::Entrance(machine)),
            (Some(machine), Kind::Services) => Ok(Self::ServiceProxy(machine)),
            _ => Err(InvalidValue::new("a proxy that carries routes, such as `machine:web/ingress`", text)),
        }
    }
}

impl From<&Carrier> for Address {
    fn from(carrier: &Carrier) -> Self {
        let part = match carrier {
            Carrier::Entrance(_) => Segment::Ingress,
            Carrier::ServiceProxy(_) => Segment::Services,
        };
        Self::from(carrier.machine()).child(part)
    }
}

impl Carrier {
    #[must_use]
    pub const fn machine(&self) -> &Id<{ Kind::Machine }> {
        match self {
            Self::Entrance(machine) | Self::ServiceProxy(machine) => machine,
        }
    }

    #[must_use]
    pub fn place(&self) -> ComputeTarget { self.machine().clone().into() }

    pub(crate) const fn is_entrance(&self) -> bool { matches!(self, Self::Entrance(_)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Version {
    pub weight: NonZero<u32>,
    pub backends: BTreeMap<String, ComputeTarget>,
    pub routes: Routes,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Publication {
    pub file: String,
    #[serde_as(as = "Vec<(_, _)>")]
    pub split: BTreeMap<Revision, Version>,
    #[serde_as(as = "Option<Vec<(_, _)>>")]
    pub former: Option<BTreeMap<Revision, Version>>,
    pub routes: RouteState<Carrier>,
    pub clusters: RouteState<Id<{ Kind::Cluster }>, Traffic>,
}

impl Publication {
    // --- [REVISIONS]

    pub(crate) fn label(Revision { at, id }: Revision) -> String { format!("{id}_{}", at.as_microsecond()) }

    pub(crate) fn revision(label: &str) -> Option<Revision> {
        let (id, micros) = label.split_once('_')?;
        Some(Revision { at: Timestamp::from_microsecond(micros.parse().ok()?).ok()?, id: id.parse().ok()? })
    }

    // --- [HOSTNAMES]

    pub(crate) fn serving(&self) -> impl Iterator<Item = &Version> { self.former.as_ref().filter(|_| self.is_switching()).unwrap_or(&self.split).values() }

    pub fn hostnames(&self) -> impl Iterator<Item = &Hostname> { self.serving().flat_map(|version| version.routes.hostnames.keys()) }

    pub(crate) fn leads(&self, host: &Hostname) -> bool { self.hostnames().any(|led| led == host) }

    pub(crate) fn answers(&self, host: &Hostname, visibility: Visibility) -> bool {
        self.serving().filter_map(|version| version.routes.hostnames.get(host)).flatten().any(|route| route.visibility == visibility)
    }

    // --- [CARRIERS]

    pub(crate) const fn is_switching(&self) -> bool { matches!(self.routes, RouteState::Switching(_)) || matches!(self.clusters, RouteState::Switching(_)) }

    pub(crate) fn is_empty(&self) -> bool { !self.is_switching() && self.routes.served().all(|(_, routes)| routes.is_empty()) && self.clusters.served().all(|(_, traffic)| traffic.is_empty()) }

    pub(crate) fn names(&self) -> BTreeMap<Id<{ Kind::Cluster }>, Names> {
        self.clusters.served().filter(|(_, traffic)| !traffic.is_empty()).map(|(cluster, traffic)| (cluster.clone(), traffic.into())).collect()
    }

    pub(crate) fn knows(&self, carrier: &Carrier) -> bool { self.routes.served().any(|(known, _)| known == carrier) }

    pub(crate) fn is_entered(&self) -> bool { self.routes.served().any(|(carrier, routes)| carrier.is_entrance() && !routes.is_empty()) }

    pub(crate) fn is_routed(&self) -> bool { iter::chain(&self.split, self.former.iter().flatten()).any(|(_, version)| !version.routes.is_empty()) }

    fn fronted(&self) -> impl Iterator<Item = &Id<{ Kind::Machine }>> {
        self.routes.served().filter(|(carrier, routes)| !carrier.is_entrance() && !routes.is_empty()).map(|(carrier, _)| carrier.machine())
    }

    pub(crate) fn is_answered_by(&self, carrier: &Carrier) -> bool { self.routes.routes(carrier).is_some_and(|routes| !routes.is_empty()) }

    fn is_carried_by(&self, carrier: &Carrier) -> bool {
        let next = self.routes.changes().filter(|_| self.is_switching()).and_then(|changes| changes.get(carrier)).map(|change| &change.next);
        self.is_answered_by(carrier) || next.is_some_and(|routes| !routes.is_empty())
    }

    pub(crate) fn lacks(&self, carrier: &Carrier, exposure: &Exposure) -> bool {
        let is_entered = || self.clusters.served().any(|(_, traffic)| !traffic.routes.is_empty()) && self.split.values().any(|version| exposure.admits(&version.routes));
        !self.is_answered_by(carrier) && (self.routes.served().any(|(_, routes)| !routes.is_empty()) || is_entered())
    }

    pub(crate) fn is_returnable(&self) -> bool { self.routes.changes().into_iter().flatten().any(|(_, change)| !change.previous.is_empty()) }

    #[must_use]
    pub(crate) fn without(self, carrier: &Carrier) -> Self { Self { routes: self.routes.without(carrier), ..self } }

    #[must_use]
    pub fn joined(self, joining: impl IntoIterator<Item = (Carrier, Change)>) -> Self {
        let routes = match self.routes {
            RouteState::Serving(routes) => RouteState::Serving(routes.into_iter().chain(joining.into_iter().map(|(carrier, change)| (carrier, change.next))).collect()),
            RouteState::Switched(changes) => RouteState::Switched(changes.into_iter().chain(joining).collect()),
            RouteState::Switching(changes) => RouteState::Switching(changes),
        };
        Self { routes, ..self }
    }

    // --- [BACKENDS]

    pub(crate) fn backends(&self) -> impl Iterator<Item = (&String, &ComputeTarget)> { iter::chain(&self.split, self.former.iter().flatten()).flat_map(|(_, version)| &version.backends) }

    fn routed(&self) -> impl Iterator<Item = &String> {
        let unsettled = self.former.iter().filter(|_| self.is_switching()).flatten();
        iter::chain(&self.split, unsettled).flat_map(|(_, version)| version.backends.keys())
    }

    pub(crate) fn without_backends(&self, is_leaving: impl Fn(&str) -> bool) -> BTreeMap<Revision, Version> {
        let versions = self.split.iter().map(|(revision, version)| {
            let backends = version.backends.iter().filter(|(identity, _)| !is_leaving(identity)).map(|(identity, place)| (identity.clone(), place.clone()));
            (*revision, Version { backends: backends.collect(), ..version.clone() })
        });
        versions.collect()
    }

    pub(crate) fn runs_on(&self, place: &ComputeTarget) -> bool { self.backends().any(|(_, on)| on == place) }

    #[must_use]
    pub(crate) fn settled(self) -> Self { if self.is_switching() { self } else { Self { former: None, routes: self.routes.settled(), clusters: self.clusters.settled(), ..self } } }
}

// --- [NAMES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Announcement {
    pub zone: Address,
    pub destination: Option<Destination>,
}

impl Announcement {
    pub(crate) fn new(Addressed { zone, route, .. }: &Addressed, ingress: Option<&Ingress>) -> Self {
        let entered = |Ingress { entrances, ttl, .. }: &Ingress| Destination::Entrances { entrances: entrances.clone(), ttl: *ttl };
        Self { zone: zone.id().into(), destination: route.edge.clone().map(Destination::Edge).or_else(|| ingress.map(entered)) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Destination {
    Edge(Edge),
    Entrances { entrances: NEVec<route::Entrance>, ttl: Option<NonZero<u32>> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostnameRecords {
    pub declared: Box<DnsZone>,
    pub account: Option<String>,
    pub visibility: Visibility,
    pub is_moving: bool,
    pub publication: zirbana_dns::Publication,
    pub mirror: Option<zirbana_dns::Publication>,
}

impl Staged for HostnameRecords {
    fn stage(&self) -> &'static str {
        let unfinished = iter::chain([&self.publication], &self.mirror).find(|copy| copy.stage != Stage::Served);
        match unfinished.unwrap_or(&self.publication).stage {
            Stage::Unsent { .. } => "unsent",
            Stage::Sent { .. } => "sent",
            Stage::Accepted { .. } => "accepted",
            Stage::Served => "served",
        }
    }

    fn exclusion(&self, _: &Name) -> Option<String> { None }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

zirbana::Rewrite! {
    Infrastructure:
    Change<Traffic>,
    Traffic,
}

fn after(from: Timestamp, drain: Option<Duration>) -> Timestamp { from.checked_add(drain.map_or_default(core::time::Duration::from)).unwrap_or(Timestamp::MAX) }

impl<K: Ord + fmt::Display + Rewrite<Infrastructure>, R: Rewrite<Infrastructure>> Rewrite<Infrastructure> for RouteState<K, R>
where Change<R>: Rewrite<Infrastructure>
{
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self {
        match self {
            Self::Serving(routes) => Self::Serving(Rewrite::<Infrastructure>::rewritten(routes, rewriter)),
            Self::Switching(changes) => Self::Switching(Rewrite::<Infrastructure>::rewritten(changes, rewriter)),
            Self::Switched(changes) => Self::Switched(Rewrite::<Infrastructure>::rewritten(changes, rewriter)),
        }
    }
}

impl Snapshot {
    // --- [PUBLICATIONS]

    pub(crate) fn publication(&self, workload: &Address) -> Option<&Publication> { self.publications.get(&workload.child(Segment::Ingress)) }

    pub(crate) fn published(&self) -> impl Iterator<Item = (Address, &Publication)> { self.publications.iter().filter_map(|(address, publication)| Some((address.parent()?, publication))) }

    pub fn led_into(&self, cluster: &Id<{ Kind::Cluster }>) -> impl Iterator<Item = (Address, &Publication)> {
        self.published().filter(move |(_, publication)| publication.clusters.routes(cluster).is_some())
    }

    pub(crate) fn led(&self) -> impl Iterator<Item = &Hostname> { self.publications.values().flat_map(Publication::hostnames) }

    pub(crate) fn leads(&self, host: &Hostname) -> bool { self.led().any(|led| led == host) }

    pub(crate) fn answered_directly(&self) -> impl Iterator<Item = &Hostname> {
        let led = self.publications.values().flat_map(Publication::serving).flat_map(|version| version.routes.led());
        led.filter(|led| led.route.visibility == Visibility::Public && led.edge.is_none()).map(|led| led.hostname)
    }

    pub(crate) fn backends(&self) -> BTreeMap<ComputeTarget, BTreeSet<String>> {
        grouped(self.publications.values().flat_map(Publication::backends).map(|(identity, place)| (place.clone(), [identity.clone()])))
    }

    pub(crate) fn routed(&self, at: Timestamp) -> BTreeSet<&str> {
        let withdrawn = self.entered().filter(|(machine, _)| !self.is_off(machine.name())).filter_map(|(_, entrance)| entrance.withdrawal.as_ref());
        let withdrawn = withdrawn.filter(|withdrawal| withdrawal.is_cached(at)).flat_map(|withdrawal| &withdrawal.backends);
        self.publications.values().flat_map(Publication::routed).chain(withdrawn).map(String::as_str).collect()
    }

    // --- [CALLERS]

    pub(crate) fn fronting(&self, process: &Address) -> BTreeMap<Id<{ Kind::Machine }>, NonZero<u16>> {
        self.services.fronting(process).filter(|(machine, _)| self.retains_work(machine.name())).map(|(machine, port)| (machine.clone(), port)).collect()
    }

    pub(crate) fn lacks_fronts(&self, process: &Address) -> bool {
        let (publication, fronting) = (self.publication(process), self.fronting(process));
        let has_copies = || self.replicas.get(process).is_some_and(|replicas| replicas.serving().next().is_some());
        !publication.into_iter().flat_map(Publication::fronted).eq(fronting.keys()) && (publication.is_some() || has_copies())
    }

    // --- [ENTRANCES]

    pub(crate) fn entrance(&self, machine: &Id<{ Kind::Machine }>) -> Option<&Entrance> { self.entrances.get(&Address::from(machine).child(Segment::Ingress)) }

    pub(crate) fn ordered_at(&self, machine: &Id<{ Kind::Machine }>) -> Option<SecretSlice<u8>> {
        let storage = self.ordered.get(&Address::from(machine).child(Segment::Ingress))?;
        Some(storage.expose_secret().as_bytes().to_vec().into())
    }

    pub(crate) fn entered(&self) -> impl Iterator<Item = (Id<{ Kind::Machine }>, &Entrance)> {
        self.entrances.iter().filter_map(|(address, entrance)| Some((Id::try_from(&address.parent()?).ok()?, entrance)))
    }

    pub(crate) fn exposure(&self) -> Exposure { self.serving().map(|(_, entrance)| &entrance.exposure).collect() }

    pub(crate) fn serving(&self) -> impl Iterator<Item = (Id<{ Kind::Machine }>, &Entrance)> {
        self.entered().filter(|(machine, entrance)| entrance.withdrawal.is_none() && self.retains_work(machine.name()))
    }

    pub(crate) fn serving_machines(&self) -> impl Iterator<Item = Id<{ Kind::Machine }>> { self.serving().map(|(machine, _)| machine) }

    pub(crate) fn may_return(&self, machine: &Id<{ Kind::Machine }>) -> bool {
        let withdrawal = self.entrance(machine).and_then(|entrance| entrance.withdrawal.as_ref());
        withdrawal.is_some_and(|withdrawal| !matches!(withdrawal.cause, WithdrawalCause::Requested { .. })) && self.is_open_to_visitors(machine)
    }

    pub(crate) fn withdrawn(&self) -> impl Iterator<Item = (Id<{ Kind::Machine }>, &Withdrawal)> { self.entered().filter_map(|(machine, entrance)| Some((machine, entrance.withdrawal.as_ref()?))) }

    pub(crate) fn carried(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (Address, &Publication)> {
        let carrier = Carrier::Entrance(machine.clone());
        self.published().filter(move |(_, publication)| publication.is_carried_by(&carrier))
    }

    #[must_use]
    pub fn lacking(&self, machine: &Id<{ Kind::Machine }>) -> BTreeSet<Address> {
        let (carrier, exposure) = (Carrier::Entrance(machine.clone()), self.exposure());
        let is_serving = self.serving_machines().any(|serving| serving == *machine);
        self.published().filter(|(_, publication)| is_serving && publication.lacks(&carrier, &exposure)).map(|(workload, _)| workload).collect()
    }

    pub(crate) fn incomplete(&self) -> BTreeSet<Address> { self.serving_machines().flat_map(|machine| self.lacking(&machine)).collect() }

    #[must_use]
    pub fn is_only_entrance(&self, machine: &Id<{ Kind::Machine }>) -> bool {
        let others = self.serving_machines().filter(|other| other != machine).map(Carrier::Entrance).collect::<Vec<_>>();
        let shows = |(cluster, traffic): (&Id<{ Kind::Cluster }>, &Traffic)| {
            let gateway = self.entrances.get(&Address::from(cluster).child(Segment::Ingress)).filter(|_| !traffic.routes.is_empty());
            gateway.is_some_and(|gateway| !(gateway.exposure.public.is_empty() && gateway.hostnames.is_empty()))
        };
        let is_direct = |publication: &Publication| publication.split.values().flat_map(|version| version.routes.led()).all(|led| led.route.visibility == Visibility::Public && led.edge.is_none());
        let is_elsewhere = |publication: &Publication| others.iter().any(|other| publication.is_answered_by(other)) || (publication.clusters.served().any(shows) && is_direct(publication));
        self.entrance(machine).is_some() && self.carried(machine).any(|(_, publication)| !is_elsewhere(publication))
    }

    pub(crate) fn own_addresses(&self, machine: &Id<{ Kind::Machine }>) -> BTreeSet<IpAddr> {
        let others = self.serving().filter(|(other, _)| other != machine).map(|(_, entrance)| &entrance.exposure);
        let shared = others.flat_map(|Exposure { public, private }| iter::chain(public, private)).collect::<BTreeSet<_>>();
        let own = self.entrance(machine).into_iter().flat_map(|Entrance { exposure: Exposure { public, private }, .. }| iter::chain(public, private));
        own.filter(|address| !shared.contains(address)).copied().collect()
    }

    #[must_use]
    pub fn drain_left(&self, machine: &Id<{ Kind::Machine }>, now: Timestamp) -> core::time::Duration {
        let carried = self.carried(machine).map(|(workload, _)| after(now, self.drain(&workload)));
        let withdrawn = self.entrance(machine).and_then(|entrance| entrance.withdrawal.as_ref()?.ends());
        let until = self.draining.values().copied().chain(carried).chain(withdrawn).max();
        until.and_then(|until| until.duration_since(now).try_into().ok()).unwrap_or_default()
    }

    pub(crate) fn forget_drained(&mut self, is_written: impl Fn(&Address) -> bool) {
        let now = Timestamp::now();
        self.draining.retain(|address, until| *until > now || !is_written(&address.operation()));
    }

    fn drain(&self, workload: &Address) -> Option<Duration> {
        let copies = self.replicas.get(workload).into_iter().flat_map(|replicas| replicas.members.values()).map(|member| member.drain);
        copies.chain(self.work(workload).and_then(Container::work).map(|container| container.keep.drains_within())).max()
    }

    pub(crate) fn is_occupied(&self, machine: &Id<{ Kind::Machine }>) -> bool {
        let place = machine.clone().into();
        self.entrance(machine).is_some() || self.publications.values().any(|publication| publication.runs_on(&place))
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
            Ok(())
        });
        recording.await
    }

    pub(crate) async fn leave_out(&self, workload: &Address, carrier: &Carrier) -> Result<(), StateFailure> {
        let leaving = self.update(|state| {
            let address = workload.child(Segment::Ingress);
            let left = state.publications.remove(&address).map(|publication| publication.without(carrier));
            state.publications.extend(left.filter(|publication| !publication.is_empty()).map(|publication| (address, publication)));
            Ok(())
        });
        leaving.await
    }

    pub(crate) async fn record_entrance(&self, machine: &Id<{ Kind::Machine }>, change: impl FnOnce(Option<Entrance>) -> Option<Entrance>) -> Result<(), StateFailure> {
        let recording = self.update(|state| {
            let address = Address::from(machine).child(Segment::Ingress);
            let entrance = change(state.entrances.remove(&address));
            if entrance.is_none() {
                state.ordered.remove(&address);
            }
            state.entrances.extend(entrance.map(|entrance| (address, entrance)));
            Ok(())
        });
        recording.await
    }
}
