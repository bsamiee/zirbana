use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Comparison, Difference, Identity, Observation, Provider, Refusal, SyncStatus};

use crate::topology::NetworkSpec;

// --- [MODULES] -------------------------------------------------------------------------

mod packet_filter;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const INTERNET: [IpNet; 2] = [IpNet::new_assert(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0), IpNet::new_assert(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::From, derive_more::TryInto, strum::EnumTryAs, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Resource {
    Network(Network),
    Subnet(Subnet),
    Firewall(Firewall),
    NatGateway(NatGateway),
    Peering(Peering),
    IpForwarding(IpForwarding),
    RouteTable(RouteTable),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum State {
    Pending,
    Active,
    Stale,
    Deleting,
}

// --- [NETWORKS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NetworkCapabilities {
    pub ranges: NetworkRanges = NetworkRanges::Declared,
    pub routes: &'static [RouteTarget] = &[RouteTarget::Gateway],
    pub assigns_ipv6: bool = false,
    pub exempts_next_hops: bool = false,
    pub admits: Reach = Reach::Peers,
    pub internet_gateway: bool = false,
}

impl NetworkCapabilities {
    #[must_use]
    pub fn internet_routes(self, prefix: IpNet, ipv6: bool, declared: impl IntoIterator<Item = IpNet>) -> BTreeSet<IpNet> {
        let defaults = declared.into_iter().filter(|route| route.prefix_len() == 0).collect::<BTreeSet<_>>();
        let public = self.internet_gateway && !defaults.iter().any(|route| route.contains(&prefix));
        INTERNET.into_iter().filter(|route| public && (route.contains(&prefix) || ipv6 && route.addr().is_ipv6()) && !defaults.contains(route)).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteTarget {
    Gateway,
    Peer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkRanges {
    Declared,
    Single,
    OfSubnets,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reach {
    Nothing,
    Network,
    Peers,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Network {
    pub prefixes: BTreeSet<IpNet>,
    pub account: Option<String>,
    pub region: Option<String>,
    #[serde(default)]
    pub default: bool,
}

impl Network {
    #[must_use]
    pub fn covers(&self, prefixes: &BTreeSet<IpNet>, ipv6: bool, ranges: NetworkRanges) -> bool { self.address_space(prefixes, ipv6, ranges).status() == SyncStatus::Synced }

    fn address_space(&self, prefixes: &BTreeSet<IpNet>, ipv6: bool, ranges: NetworkRanges) -> Comparison {
        let is_assigned = |range: &IpNet| ipv6 && range.addr().is_ipv6();
        let is_kept = self.prefixes.iter().all(|range| is_assigned(range) || prefixes.iter().any(|wanted| wanted.contains(range)));
        let is_ranged = match ranges {
            NetworkRanges::Declared => prefixes.is_subset(&self.prefixes),
            NetworkRanges::Single => !self.prefixes.is_empty(),
            NetworkRanges::OfSubnets => self.prefixes.is_empty(),
        };
        let differences =
            [(!is_kept || !is_ranged).then(|| Difference::new("prefixes", prefixes, &self.prefixes)), (ipv6 && !self.prefixes.iter().any(is_assigned)).then(|| Difference::new("ipv6", true, false))];
        Comparison {
            refusal: (!is_kept).then_some(Refusal::Unsupported("its address ranges can grow and not shrink")),
            differences: differences.into_iter().flatten().collect(),
            ..Comparison::default()
        }
    }
}

impl zirbana_accounts::Resource for Network {
    type Change<'input> = &'input NetworkSpec;
    type Request<'input> = &'input NetworkSpec;
    type Capabilities = NetworkCapabilities;

    fn compare(found: &Observation<Self>, wanted: &&NetworkSpec, _: Provider, NetworkCapabilities { ranges, .. }: NetworkCapabilities) -> Comparison {
        Comparison { is_changing: !found.ready, ..found.observed.address_space(&wanted.prefixes, wanted.ipv6, ranges) }
    }

    fn removal(found: &Observation<Self>) -> SyncStatus { if found.observed.default { SyncStatus::Synced } else { SyncStatus::OutOfSync } }
}

impl From<&NetworkSpec> for &'static str {
    fn from(_: &NetworkSpec) -> Self { "prefixes" }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Subnet {
    pub network: String,
    pub prefixes: BTreeSet<IpNet>,
    pub assigns_ipv6: bool,
    pub location: Option<String>,
    pub default: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct SubnetRequest<'input> {
    pub network: &'input str,
    pub prefix: IpNet,
    pub ipv6: bool,
    pub location: Option<&'input str>,
}

impl From<SubnetRequest<'_>> for &'static str {
    fn from(_: SubnetRequest<'_>) -> Self { "prefixes" }
}

impl zirbana_accounts::Resource for Subnet {
    type Change<'input> = SubnetRequest<'input>;
    type Request<'input> = SubnetRequest<'input>;

    fn compare(found: &Observation<Self>, wanted: &SubnetRequest<'_>, _: Provider, (): ()) -> Comparison {
        let held = [&found.location.region, &found.location.zone, &found.observed.location];
        let is_placed = wanted.location.is_none_or(|place| held.iter().all(|location| location.is_none()) || held.into_iter().flatten().any(|location| location == place));
        let is_ranged = found.observed.prefixes.contains(&wanted.prefix);
        let refusal = (!is_ranged).then_some("its address range cannot change").or((!is_placed).then_some("it is in another zone or region, which cannot change")).map(Refusal::Unsupported);
        let differences = [
            (!is_ranged).then(|| Difference::new("prefixes", [wanted.prefix], &found.observed.prefixes)),
            (!is_placed).then(|| Difference::new("location", wanted.location, held)),
            (wanted.ipv6 && !found.observed.assigns_ipv6).then(|| Difference::new("ipv6", true, false)),
        ];
        Comparison { refusal, is_changing: !found.ready, differences: differences.into_iter().flatten().collect() }
    }

    fn removal(found: &Observation<Self>) -> SyncStatus { if found.observed.default { SyncStatus::Synced } else { SyncStatus::OutOfSync } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Peering {
    pub network: String,
    pub remote: String,
    pub state: State,
}

#[derive(Debug, Clone, Copy)]
pub struct PeeringRequest<'input> {
    pub network: &'input str,
    pub remote: &'input str,
    pub peer: &'input Network,
    pub accepts: bool,
}

impl zirbana_accounts::Resource for Peering {
    type Change<'input> = PeeringRequest<'input>;
    type Request<'input> = PeeringRequest<'input>;

    fn compare(found: &Observation<Self>, wanted: &PeeringRequest<'_>, _: Provider, (): ()) -> Comparison {
        let state = found.observed.state;
        let status = match state {
            State::Deleting => SyncStatus::Progressing,
            State::Active => SyncStatus::Synced,
            State::Pending if !wanted.accepts => SyncStatus::Synced,
            State::Pending | State::Stale => SyncStatus::OutOfSync,
        };
        Comparison::of(status, Difference::new("state", State::Active, state))
    }

    fn removal(found: &Observation<Self>) -> SyncStatus { ending(found.observed.state, found.failure.as_ref()) }
}

// --- [OCCUPANTS]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Occupant {
    #[display("machine {}", _0.id)]
    Machine(Identity),
    #[display("NAT gateway {_0}")]
    NatGateway(String),
    Other(String),
}

// --- [NAT_GATEWAYS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NatGatewayCapabilities {
    pub attaches_subnets: bool,
    pub replaces_addresses: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NatGateway {
    pub state: State,
    pub size: Option<NonZero<u64>>,
    pub placements: BTreeSet<Placement>,
    pub addresses: BTreeSet<Ipv4Addr>,
    pub timeouts: TimeoutSeconds,
}

#[derive(Debug, Clone, Copy)]
pub struct NatGatewayRequest<'input> {
    pub network: &'input str,
    pub subnet: &'input str,
    pub size: Option<NonZero<u64>>,
    pub addresses: &'input BTreeSet<Ipv4Addr>,
    pub timeouts: TimeoutSeconds,
}

impl zirbana_accounts::Resource for NatGateway {
    type Change<'input> = NatGatewayRequest<'input>;
    type Request<'input> = NatGatewayRequest<'input>;
    type Capabilities = NatGatewayCapabilities;

    fn compare(found: &Observation<Self>, wanted: &NatGatewayRequest<'_>, _: Provider, capabilities: NatGatewayCapabilities) -> Comparison {
        let held = &found.observed;
        let (is_active, is_left) = (held.state == State::Active, held.state == State::Stale);
        let is_around = |place: &Placement| place.network == wanted.network && place.subnet.as_deref().is_none_or(|subnet| subnet == wanted.subnet);
        let needs_subnet = !held.placements.iter().any(is_around);
        let may_attach = held.placements.is_empty() && (!is_active || capabilities.attaches_subnets);
        let is_addressed = if capabilities.replaces_addresses { wanted.addresses.is_empty() || *wanted.addresses == held.addresses } else { wanted.addresses.is_subset(&held.addresses) };
        let is_other = !is_left && needs_subnet && !may_attach || is_active && !capabilities.replaces_addresses && !is_addressed;
        let differences = [
            is_left.then(|| Difference::new("state", State::Active, held.state)),
            (needs_subnet && is_active).then(|| Difference::new("subnets", [wanted.subnet], held.placements.iter().filter_map(|place| place.subnet.as_deref()).collect::<Vec<_>>())),
            (!is_addressed).then(|| Difference::new("addresses", wanted.addresses, &held.addresses)),
            wanted.size.filter(|size| held.size != Some(*size)).map(|size| Difference::new("size", size, held.size)),
            (wanted.timeouts.or(held.timeouts) != held.timeouts).then(|| Difference::new("timeouts", wanted.timeouts, held.timeouts)),
        ];
        Comparison {
            refusal: is_other.then_some(Refusal::State("the NAT gateway belongs to another subnet or fixed address")),
            is_changing: !is_active && !is_left,
            differences: differences.into_iter().flatten().collect(),
        }
    }

    fn removal(found: &Observation<Self>) -> SyncStatus { ending(found.observed.state, found.failure.as_ref()) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Placement {
    #[serde(alias = "vpc_uuid")]
    pub network: String,
    #[serde(default, alias = "subnet_uuid")]
    pub subnet: Option<String>,
    #[serde(default, alias = "default_gateway")]
    pub default_gateway: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct TimeoutSeconds {
    #[serde(alias = "tcp_timeout_seconds")]
    pub tcp: Option<NonZero<u32>>,
    #[serde(alias = "udp_timeout_seconds")]
    pub udp: Option<NonZero<u32>>,
    #[serde(alias = "icmp_timeout_seconds")]
    pub icmp: Option<NonZero<u32>>,
}

impl TimeoutSeconds {
    #[must_use]
    pub fn or(self, held: Self) -> Self { Self { tcp: self.tcp.or(held.tcp), udp: self.udp.or(held.udp), icmp: self.icmp.or(held.icmp) } }
}

// --- [ROUTES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RouteTable {
    pub network: String,
    pub subnets: BTreeSet<String>,
    pub routes: BTreeSet<Route>,
    pub inherited: BTreeSet<Route>,
}

#[derive(Debug, Clone)]
pub struct RouteTableRequest<'input> {
    pub network: &'input str,
    pub subnet: &'input str,
    pub routes: BTreeMap<IpNet, Option<NextHop>>,
    pub deferred: BTreeSet<IpNet>,
    pub members: Vec<&'input Machine>,
}

impl RouteTableRequest<'_> {
    pub(crate) fn keeps(&self, route: &Route) -> bool { self.deferred.contains(&route.destination) || self.routes.get(&route.destination) == Some(&route.next_hop) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Machine {
    pub identity: Identity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<uuid::Uuid>,
    pub zone: Option<String>,
}

impl zirbana_accounts::Resource for RouteTable {
    type Change<'input> = RouteTableRequest<'input>;
    type Request<'input> = RouteTableRequest<'input>;

    fn compare(found: &Observation<Self>, wanted: &RouteTableRequest<'_>, _: Provider, (): ()) -> Comparison {
        let table = &found.observed;
        let is_routed = |(destination, hop): (&IpNet, &Option<NextHop>)| match (table.at(*destination), hop) {
            (held, None) => held.is_none() && !table.inherited.iter().any(|route| route.destination == *destination && route.owned),
            (held, Some(_)) => held.map_or(&table.inherited, |_| &table.routes).iter().any(|route| route.destination == *destination && route.ready && route.next_hop == *hop),
        };
        let is_kept = table.routes.iter().all(|route| !route.owned || wanted.keeps(route));
        let differences = [
            (!table.subnets.contains(wanted.subnet)).then(|| Difference::new("subnets", [wanted.subnet], &table.subnets)),
            (!is_kept || !wanted.routes.iter().all(is_routed)).then(|| Difference::new("routes", wanted.routes.iter().collect::<Vec<_>>(), &table.routes)),
        ];
        Comparison { is_changing: !found.ready, differences: differences.into_iter().flatten().collect(), ..Comparison::default() }
    }
}

impl RouteTable {
    #[must_use]
    pub fn at(&self, destination: IpNet) -> Option<&Route> { self.routes.iter().find(|route| route.destination == destination) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Route {
    pub destination: IpNet,
    pub id: String,
    pub next_hop: Option<NextHop>,
    pub owned: bool,
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, strum::EnumTryAs, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum NextHop {
    Address(IpAddr),
    Interface(String),
    InternetGateway(String),
    Machine(String),
    NatGateway(String),
    Peering(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IpForwarding {
    pub network: String,
    pub enabled: bool,
    pub next_hops: BTreeSet<NextHop>,
}

#[derive(Debug, Clone, Copy)]
pub struct IpForwardingRequest<'input> {
    pub network: &'input str,
    pub subnet: &'input str,
    pub machine: &'input Machine,
}

impl zirbana_accounts::Resource for IpForwarding {
    type Change<'input> = IpForwardingRequest<'input>;
    type Request<'input> = IpForwardingRequest<'input>;

    fn compare(found: &Observation<Self>, wanted: &IpForwardingRequest<'_>, _: Provider, (): ()) -> Comparison {
        let refusal = (!found.observed.enabled && wanted.machine.owner.is_none()).then_some(Refusal::Foreign);
        let differences = (!found.observed.enabled).then(|| Difference::new("enabled", true, false));
        Comparison { refusal, is_changing: !found.ready, differences: Vec::from_iter(differences) }
    }

    fn removal(found: &Observation<Self>) -> SyncStatus { if found.observed.enabled { SyncStatus::OutOfSync } else { SyncStatus::Synced } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn ending(state: State, failure: Option<&String>) -> SyncStatus {
    match (state, failure) {
        (State::Deleting, Some(_)) => SyncStatus::Synced,
        (State::Deleting, None) => SyncStatus::Progressing,
        _ => SyncStatus::OutOfSync,
    }
}

pub(crate) fn overlap(left: &IpNet, right: &IpNet) -> bool { left.contains(right) || right.contains(left) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use packet_filter::{Firewall, FirewallRequest, IngressRule, NativeRule, Ports, Protocol};
