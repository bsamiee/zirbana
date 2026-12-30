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
    pub ipv6: Option<Ipv6Ranges> = None,
    pub explicit_routes: ExplicitRoutes = ExplicitRoutes::Machines,
    pub exempts_next_hops: bool = false,
    pub admits: Reach = Reach::Peers,
    pub firewall: FirewallEffects = FirewallEffects { .. },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ipv6Ranges {
    External,
    Internal { within: IpNet },
}

impl Ipv6Ranges {
    pub(crate) fn fault(ranges: Option<Self>, access: Ipv6Access, is_assigned: bool) -> Option<Refusal> {
        match (ranges, access) {
            (None, _) => Some(Refusal::Unsupported("the provider assigns no IPv6 range to a subnet")),
            (Some(Self::External), Ipv6Access::Internal) => Some(Refusal::Unsupported("the ranges the provider assigns are public")),
            (Some(Self::External), Ipv6Access::External) | (Some(Self::Internal { .. }), Ipv6Access::Internal) => (!is_assigned).then_some(Refusal::Invalid("its network needs an IPv6 range too")),
            (Some(Self::Internal { .. }), Ipv6Access::External) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ExplicitRoutes {
    Machines,
    NatGateways,
    All,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FirewallEffects {
    pub denies_unlisted: bool = false,
    pub ends_connections: bool = true,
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
            NetworkRanges::OfSubnets => self.prefixes.iter().all(is_assigned),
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

    const KIND: &'static str = "network";

    fn compare(found: &Observation<Self>, wanted: &&NetworkSpec, _: Provider, NetworkCapabilities { ranges, .. }: NetworkCapabilities) -> Comparison {
        Comparison { is_changing: !found.ready, ..found.observed.address_space(&wanted.prefixes, wanted.ipv6, ranges) }
    }

    fn removal(found: &Observation<Self>) -> SyncStatus { if found.observed.default { SyncStatus::Synced } else { SyncStatus::OutOfSync } }
}

impl From<&NetworkSpec> for &'static str {
    fn from(_: &NetworkSpec) -> Self { "prefixes" }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum Ipv6Access {
    Internal,
    External,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SubnetCapabilities {
    pub withdraws_ipv6: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Subnet {
    pub network: String,
    pub prefixes: BTreeSet<IpNet>,
    pub ipv6: Option<Ipv6Access>,
    pub location: Option<String>,
    pub default: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ipv6Assignment {
    Unmanaged,
    Absent,
    Access(Ipv6Access),
}

impl From<Option<Ipv6Access>> for Ipv6Assignment {
    fn from(access: Option<Ipv6Access>) -> Self { access.map_or(Self::Absent, Self::Access) }
}

impl Ipv6Assignment {
    const fn access(self) -> Option<Ipv6Access> {
        match self {
            Self::Access(access) => Some(access),
            Self::Unmanaged | Self::Absent => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SubnetRequest<'input> {
    pub network: &'input str,
    pub prefix: IpNet,
    pub ipv6: Ipv6Assignment,
    pub location: Option<&'input str>,
}

impl From<SubnetRequest<'_>> for &'static str {
    fn from(_: SubnetRequest<'_>) -> Self { "prefixes" }
}

impl zirbana_accounts::Resource for Subnet {
    type Change<'input> = SubnetRequest<'input>;
    type Request<'input> = SubnetRequest<'input>;
    type Capabilities = SubnetCapabilities;

    const KIND: &'static str = "subnet";

    fn compare(found: &Observation<Self>, wanted: &SubnetRequest<'_>, _: Provider, SubnetCapabilities { withdraws_ipv6 }: SubnetCapabilities) -> Comparison {
        let held = [&found.location.region, &found.location.zone, &found.observed.location];
        let is_numbered = match wanted.ipv6 {
            Ipv6Assignment::Unmanaged => true,
            Ipv6Assignment::Absent => found.observed.ipv6.is_none() || wanted.prefix.addr().is_ipv6(),
            Ipv6Assignment::Access(access) => found.observed.ipv6 == Some(access),
        };
        let has_no_range = wanted.ipv6.access().is_some() && !found.observed.prefixes.iter().any(|range| range.addr().is_ipv6());
        let is_fixed = !is_numbered && found.observed.ipv6.is_some() && !withdraws_ipv6;
        let is_placed = wanted.location.is_none_or(|place| held.iter().all(|location| location.is_none()) || held.into_iter().flatten().any(|location| location == place));
        let is_ranged = found.observed.prefixes.contains(&wanted.prefix);
        let refusals = [
            (!is_ranged).then_some("its address range cannot change"),
            (!is_placed).then_some("it is in another zone or region, which cannot change"),
            is_fixed.then_some("the provider neither withdraws its IPv6 range nor changes who reaches it"),
        ];
        let differences = [
            (!is_ranged).then(|| Difference::new("prefixes", [wanted.prefix], &found.observed.prefixes)),
            (!is_placed).then(|| Difference::new("location", wanted.location, held)),
            (!is_numbered && has_no_range).then(|| Difference::new("ipv6Range", true, false)),
            (!is_numbered).then(|| Difference::new("ipv6", wanted.ipv6.access(), found.observed.ipv6)),
        ];
        Comparison { refusal: refusals.into_iter().flatten().next().map(Refusal::Unsupported), is_changing: !found.ready, differences: differences.into_iter().flatten().collect() }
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

    const KIND: &'static str = "peering";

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
    #[display("subnet {_0}")]
    Subnet(String),
    #[display("NAT gateway {_0}")]
    NatGateway(String),
    #[display("peering {_0}")]
    Peering(String),
    Other(String),
}

// --- [NAT_GATEWAYS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NatGatewayCapabilities {
    pub attaches_subnets: bool,
    pub replaces_addresses: bool,
    pub takes_uplink: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NatGateway {
    pub state: State,
    pub size: Option<NonZero<u64>>,
    pub placements: BTreeSet<Placement>,
    pub uplink: Option<String>,
    pub addresses: BTreeSet<Ipv4Addr>,
    pub timeouts: TimeoutSeconds,
}

#[derive(Debug, Clone, Copy)]
pub struct NatGatewayRequest<'input> {
    pub network: &'input str,
    pub subnet: &'input str,
    pub zone: Option<&'input str>,
    pub uplink: Option<&'input str>,
    pub size: Option<NonZero<u64>>,
    pub addresses: &'input BTreeSet<Ipv4Addr>,
    pub timeouts: TimeoutSeconds,
}

impl zirbana_accounts::Resource for NatGateway {
    type Change<'input> = NatGatewayRequest<'input>;
    type Request<'input> = NatGatewayRequest<'input>;
    type Capabilities = NatGatewayCapabilities;

    const KIND: &'static str = "NAT gateway";

    fn compare(found: &Observation<Self>, wanted: &NatGatewayRequest<'_>, _: Provider, capabilities: NatGatewayCapabilities) -> Comparison {
        let held = &found.observed;
        let (is_active, is_left) = (held.state == State::Active, held.state == State::Stale);
        let is_around = |place: &Placement| place.network == wanted.network && place.subnet.as_deref().is_none_or(|subnet| subnet == wanted.subnet);
        let needs_subnet = !held.placements.iter().any(is_around);
        let may_attach = held.placements.is_empty() && (!is_active || capabilities.attaches_subnets);
        let is_addressed = if capabilities.replaces_addresses { wanted.addresses.is_empty() || *wanted.addresses == held.addresses } else { wanted.addresses.is_subset(&held.addresses) };
        let is_other = !is_left && needs_subnet && !may_attach || is_active && !capabilities.replaces_addresses && !is_addressed;
        let is_elsewhere = matches!(held.state, State::Active | State::Pending) && !held.placements.is_empty() && held.uplink.as_deref() != wanted.uplink;
        let refusals = [
            is_other.then_some(Refusal::State("the NAT gateway belongs to another subnet or fixed address")),
            is_elsewhere.then_some(Refusal::Unsupported("a NAT gateway stays in the subnet it was made in. Remove it before you order one with another uplink")),
        ];
        let differences = [
            is_left.then(|| Difference::new("state", State::Active, held.state)),
            (is_left && wanted.addresses.is_empty() && held.addresses.is_empty()).then(|| Difference::new("publicAddress", true, false)),
            (needs_subnet && is_active).then(|| Difference::new("subnets", [wanted.subnet], held.placements.iter().filter_map(|place| place.subnet.as_deref()).collect::<Vec<_>>())),
            is_elsewhere.then(|| Difference::new("uplink", wanted.uplink, &held.uplink)),
            (!is_addressed).then(|| Difference::new("addresses", wanted.addresses, &held.addresses)),
            wanted.size.filter(|size| held.size != Some(*size)).map(|size| Difference::new("size", size, held.size)),
            (wanted.timeouts.or(held.timeouts) != held.timeouts).then(|| Difference::new("timeouts", wanted.timeouts, held.timeouts)),
        ];
        Comparison { refusal: refusals.into_iter().flatten().next(), is_changing: !is_active && !is_left, differences: differences.into_iter().flatten().collect() }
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesiredRoute {
    Through(NextHop),
    Deferred,
    Absent,
}

#[derive(Debug, Clone)]
pub struct RouteTableRequest<'input> {
    pub network: &'input str,
    pub subnet: &'input str,
    pub routes: BTreeMap<IpNet, DesiredRoute>,
    pub members: Vec<&'input Machine>,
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

    const KIND: &'static str = "route table";

    fn compare(found: &Observation<Self>, request: &RouteTableRequest<'_>, _: Provider, (): ()) -> Comparison {
        let table = &found.observed;
        let desired = || request.routes.iter().filter_map(|(destination, state)| if let DesiredRoute::Through(next_hop) = state { Some((destination, next_hop)) } else { None }).collect::<Vec<_>>();
        let differences = [
            (!table.subnets.contains(request.subnet)).then(|| Difference::new("subnets", [request.subnet], &table.subnets)),
            table.changes(request).next().map(|_| Difference::new("routes", desired(), &table.routes)),
        ];
        Comparison { is_changing: !found.ready, differences: differences.into_iter().flatten().collect(), ..Comparison::default() }
    }
}

impl RouteTable {
    #[must_use]
    pub fn at(&self, destination: IpNet) -> Option<&Route> { self.routes.iter().find(|route| route.destination == destination) }

    pub fn changes<'table>(&'table self, request: &'table RouteTableRequest<'_>) -> impl Iterator<Item = RouteChange<'table>> {
        let declared = request.routes.iter().flat_map(|(&destination, state)| {
            let own = self.routes.iter().chain(self.inherited.iter().filter(|route| route.owned)).filter(|route| route.destination == destination);
            match state {
                DesiredRoute::Deferred => Vec::new(),
                DesiredRoute::Absent => own.map(RouteChange::Delete).collect(),
                DesiredRoute::Through(next_hop) => {
                    let leads = |route: &Route| route.next_hop.as_ref() == Some(next_hop);
                    let is_inherited = self.inherited.iter().any(|route| route.destination == destination && route.ready && leads(route));
                    let (right, wrong): (Vec<_>, Vec<_>) = own.partition(|route| leads(route));
                    match (right.as_slice(), wrong.as_slice()) {
                        ([], []) if is_inherited => Vec::new(),
                        ([], []) => vec![RouteChange::Create { destination, next_hop }],
                        (right, _) if right.iter().any(|route| route.ready) => wrong.into_iter().filter(|route| route.owned).map(RouteChange::Delete).collect(),
                        ([route, ..], _) | ([], [route, ..]) => vec![RouteChange::Replace { route, next_hop }],
                    }
                }
            }
        });
        let undeclared = self.routes.iter().filter(|route| route.owned && !request.routes.contains_key(&route.destination)).map(RouteChange::Delete);
        declared.chain(undeclared)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteChange<'table> {
    Create { destination: IpNet, next_hop: &'table NextHop },
    Replace { route: &'table Route, next_hop: &'table NextHop },
    Delete(&'table Route),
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
    pub marked: bool,
    pub next_hops: BTreeSet<NextHop>,
}

#[derive(Debug, Clone, Copy)]
pub struct IpForwardingRequest<'input> {
    pub network: &'input str,
    pub subnet: &'input str,
    pub machine: &'input Machine,
}

#[cfg(any(feature = "aws", feature = "azure"))]
impl IpForwarding {
    pub(crate) const MARK: &'static str = "ip-forwarding";
}

impl zirbana_accounts::Resource for IpForwarding {
    type Change<'input> = IpForwardingRequest<'input>;
    type Request<'input> = IpForwardingRequest<'input>;

    const KIND: &'static str = "IP forwarding";

    fn compare(found: &Observation<Self>, wanted: &IpForwardingRequest<'_>, _: Provider, (): ()) -> Comparison {
        let refusal = (!found.observed.enabled && wanted.machine.owner.is_none()).then_some(Refusal::Foreign);
        let differences = (!found.observed.enabled).then(|| Difference::new("enabled", true, false));
        Comparison { refusal, is_changing: !found.ready, differences: Vec::from_iter(differences) }
    }

    fn removal(found: &Observation<Self>) -> SyncStatus { if found.observed.enabled || found.observed.marked { SyncStatus::OutOfSync } else { SyncStatus::Synced } }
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

pub use packet_filter::{Firewall, FirewallRequest, IngressRule, InternetAccess, NativeRule, Ports, Protocol, Verdict};
