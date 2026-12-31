use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Comparison, Condition, Difference, Identity, Observation, Refusal, SyncStatus};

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

impl Resource {
    pub const fn is_default(&self) -> bool { matches!(self, Self::Subnet(Subnet { default: true, .. })) }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Integrity {
    #[default]
    Intact,
    Stale,
    Ended,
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

    fn compare(found: &Observation<Self>, wanted: &&NetworkSpec, NetworkCapabilities { ranges, .. }: NetworkCapabilities) -> Comparison {
        Comparison { is_changing: !found.is_ready(), ..found.observed.address_space(&wanted.prefixes, wanted.ipv6, ranges) }
    }

    fn removal(found: &Observation<Self>) -> SyncStatus { removal(&found.condition, found.observed.default) }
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

#[derive(Debug, Clone, Copy, Serialize)]
pub struct SubnetRequest<'input> {
    pub network: &'input str,
    pub prefix: IpNet,
    pub ipv6: Option<Ipv6Access> = None,
    pub keeps_ipv6: bool = false,
    pub location: Option<&'input str> = None,
}

impl zirbana_accounts::Resource for Subnet {
    type Change<'input> = SubnetRequest<'input>;
    type Request<'input> = SubnetRequest<'input>;
    type Capabilities = SubnetCapabilities;

    const KIND: &'static str = "subnet";

    fn compare(found: &Observation<Self>, wanted: &SubnetRequest<'_>, SubnetCapabilities { withdraws_ipv6 }: SubnetCapabilities) -> Comparison {
        let held = [&found.location.region, &found.location.zone, &found.observed.location];
        let is_numbered = found.observed.ipv6 == wanted.ipv6 || wanted.ipv6.is_none() && (wanted.keeps_ipv6 || wanted.prefix.addr().is_ipv6());
        let has_no_range = wanted.ipv6.is_some() && !found.observed.prefixes.iter().any(|range| range.addr().is_ipv6());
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
            (!is_numbered).then(|| Difference::new("ipv6", wanted.ipv6, found.observed.ipv6)),
        ];
        Comparison { refusal: refusals.into_iter().flatten().next().map(Refusal::Unsupported), is_changing: !found.is_ready(), differences: differences.into_iter().flatten().collect() }
    }

    fn removal(found: &Observation<Self>) -> SyncStatus { removal(&found.condition, found.observed.default) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Peering {
    pub network: String,
    pub remote: String,
    #[serde(default)]
    pub integrity: Integrity,
}

#[derive(Debug, Clone, Copy, Serialize)]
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

    fn compare(found: &Observation<Self>, wanted: &PeeringRequest<'_>, (): ()) -> Comparison {
        let (integrity, is_opened) = (found.observed.integrity, found.condition == Condition::Pending && !wanted.accepts);
        let differences = (integrity != Integrity::Intact).then(|| Difference::new("integrity", Integrity::Intact, integrity));
        Comparison { is_changing: integrity == Integrity::Intact && !found.is_ready() && !is_opened, differences: Vec::from_iter(differences), ..Comparison::default() }
    }

    fn removal(found: &Observation<Self>) -> SyncStatus { removal(&found.condition, found.observed.integrity == Integrity::Ended) }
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NatGateway {
    #[serde(default)]
    pub integrity: Integrity,
    pub size: Option<NonZero<u64>>,
    pub placements: BTreeSet<Placement>,
    pub uplink: Option<String>,
    pub addresses: BTreeSet<Ipv4Addr>,
    pub timeouts: TimeoutSeconds,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct NatGatewayRequest<'input> {
    pub network: &'input str,
    pub subnet: &'input str,
    pub zone: Option<&'input str> = None,
    pub uplink: Option<&'input str> = None,
    pub size: Option<NonZero<u64>> = None,
    pub addresses: &'input BTreeSet<Ipv4Addr> = const { &BTreeSet::new() },
    pub timeouts: TimeoutSeconds = TimeoutSeconds { .. },
}

impl zirbana_accounts::Resource for NatGateway {
    type Change<'input> = NatGatewayRequest<'input>;
    type Request<'input> = NatGatewayRequest<'input>;
    type Capabilities = NatGatewayCapabilities;

    const KIND: &'static str = "NAT gateway";

    fn compare(found: &Observation<Self>, wanted: &NatGatewayRequest<'_>, capabilities: NatGatewayCapabilities) -> Comparison {
        let held = &found.observed;
        let (is_active, is_left) = (found.is_ready(), held.integrity == Integrity::Stale);
        let is_around = |place: &Placement| place.network == wanted.network && place.subnet.as_deref().is_none_or(|subnet| subnet == wanted.subnet);
        let needs_subnet = !held.placements.iter().any(is_around);
        let may_attach = held.placements.is_empty() && (!is_active || capabilities.attaches_subnets);
        let is_addressed = if capabilities.replaces_addresses { wanted.addresses.is_empty() || *wanted.addresses == held.addresses } else { wanted.addresses.is_subset(&held.addresses) };
        let is_other = !is_left && needs_subnet && !may_attach || is_active && !capabilities.replaces_addresses && !is_addressed;
        let is_elsewhere = !is_left && found.condition != Condition::Leaving && !held.placements.is_empty() && held.uplink.as_deref() != wanted.uplink;
        let refusals = [
            is_other.then_some(Refusal::State("the NAT gateway belongs to another subnet or fixed address")),
            is_elsewhere.then_some(Refusal::Unsupported("a NAT gateway stays in the subnet it was made in. Remove it before you order one with another uplink")),
        ];
        let differences = [
            is_left.then(|| Difference::new("integrity", Integrity::Intact, held.integrity)),
            (is_left && wanted.addresses.is_empty() && held.addresses.is_empty()).then(|| Difference::new("publicAddress", true, false)),
            (needs_subnet && is_active).then(|| Difference::new("subnets", [wanted.subnet], held.placements.iter().filter_map(|place| place.subnet.as_deref()).collect::<Vec<_>>())),
            is_elsewhere.then(|| Difference::new("uplink", wanted.uplink, &held.uplink)),
            (!is_addressed).then(|| Difference::new("addresses", wanted.addresses, &held.addresses)),
            wanted.size.filter(|size| held.size != Some(*size)).map(|size| Difference::new("size", size, held.size)),
            (wanted.timeouts.or(held.timeouts) != held.timeouts).then(|| Difference::new("timeouts", wanted.timeouts, held.timeouts)),
        ];
        Comparison { refusal: refusals.into_iter().flatten().next(), is_changing: !is_active && !is_left, differences: differences.into_iter().flatten().collect() }
    }

    fn removal(found: &Observation<Self>) -> SyncStatus { removal(&found.condition, found.observed.integrity == Integrity::Ended) }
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
    pub tcp: Option<NonZero<u32>> = None,
    #[serde(alias = "udp_timeout_seconds")]
    pub udp: Option<NonZero<u32>> = None,
    #[serde(alias = "icmp_timeout_seconds")]
    pub icmp: Option<NonZero<u32>> = None,
}

impl TimeoutSeconds {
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

#[derive(Debug, Clone, Serialize)]
pub struct RouteTableRequest<'input> {
    pub network: &'input str,
    pub subnet: &'input str,
    pub routes: BTreeMap<IpNet, Option<NextHop>>,
    pub unresolved: BTreeSet<IpNet> = BTreeSet::new(),
    pub members: Vec<&'input Machine> = Vec::new(),
}

impl RouteTableRequest<'_> {
    pub(crate) fn names(&self, destination: &IpNet) -> bool { self.routes.contains_key(destination) || self.unresolved.contains(destination) }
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

    fn compare(found: &Observation<Self>, request: &RouteTableRequest<'_>, (): ()) -> Comparison {
        let table = &found.observed;
        let desired = || request.routes.iter().filter_map(|(destination, next_hop)| Some((destination, next_hop.as_ref()?))).collect::<Vec<_>>();
        let differences = [
            (!table.subnets.contains(request.subnet)).then(|| Difference::new("subnets", [request.subnet], &table.subnets)),
            table.changes(request).next().map(|_| Difference::new("routes", desired(), &table.routes)),
        ];
        Comparison { is_changing: !found.is_ready(), differences: differences.into_iter().flatten().collect(), ..Comparison::default() }
    }
}

impl RouteTable {
    pub fn at(&self, destination: IpNet) -> Option<&Route> { self.routes.iter().chain(&self.inherited).find(|route| route.destination == destination) }

    pub(crate) fn changes<'table>(&'table self, request: &'table RouteTableRequest<'_>) -> impl Iterator<Item = RouteChange<'table>> {
        let declared = request.routes.iter().flat_map(|(&destination, next_hop)| {
            let own = self.routes.iter().chain(self.inherited.iter().filter(|route| route.owned)).filter(|route| route.destination == destination);
            let Some(next_hop) = next_hop else { return own.map(RouteChange::Delete).collect() };
            let leads = |route: &Route| route.next_hop.as_ref() == Some(next_hop);
            let is_inherited = self.inherited.iter().any(|route| route.destination == destination && route.ready && leads(route));
            let (right, wrong): (Vec<_>, Vec<_>) = own.partition(|route| leads(route));
            match right.first().or(wrong.first()).copied() {
                None if is_inherited => Vec::new(),
                _ if right.iter().any(|route| route.ready) => wrong.into_iter().filter(|route| route.owned).map(RouteChange::Delete).collect(),
                former => vec![RouteChange::Write { destination, next_hop, former }],
            }
        });
        let undeclared = self.routes.iter().filter(|route| route.owned && !request.names(&route.destination)).map(RouteChange::Delete);
        declared.chain(undeclared)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RouteChange<'table> {
    Write { destination: IpNet, next_hop: &'table NextHop, former: Option<&'table Route> },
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

#[derive(Debug, Clone, Copy, Serialize)]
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

    fn compare(found: &Observation<Self>, wanted: &IpForwardingRequest<'_>, (): ()) -> Comparison {
        let refusal = (!found.observed.enabled && wanted.machine.owner.is_none()).then_some(Refusal::Foreign);
        let differences = (!found.observed.enabled).then(|| Difference::new("enabled", true, false));
        Comparison { refusal, is_changing: !found.is_ready(), differences: Vec::from_iter(differences) }
    }

    fn removal(found: &Observation<Self>) -> SyncStatus { removal(&found.condition, !found.observed.enabled && !found.observed.marked) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn removal(condition: &Condition, is_over: bool) -> SyncStatus {
    match condition {
        _ if is_over => SyncStatus::Synced,
        Condition::Leaving => SyncStatus::Progressing,
        Condition::Ready | Condition::Pending | Condition::Failed(_) => SyncStatus::OutOfSync,
    }
}

pub(crate) fn overlap(left: &IpNet, right: &IpNet) -> bool { left.contains(right) || right.contains(left) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use packet_filter::{Firewall, FirewallRequest, IngressRule, InternetAccess, NativeRule, Ports, Protocol, Verdict};
