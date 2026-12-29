use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Identity, Observation, Provider, Refusal, Standing};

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
    pub fn covers(&self, prefixes: &BTreeSet<IpNet>, ipv6: bool, provider: Provider) -> bool { self.address_space(prefixes, ipv6, provider, true) == Standing::Settled }

    fn address_space(&self, prefixes: &BTreeSet<IpNet>, ipv6: bool, provider: Provider, ready: bool) -> Standing {
        let is_assigned = |range: &IpNet| ipv6 && range.addr().is_ipv6();
        let is_kept = self.prefixes.iter().all(|range| is_assigned(range) || prefixes.iter().any(|wanted| wanted.contains(range)));
        let is_ranged = match provider {
            Provider::Digitalocean => !self.prefixes.is_empty(),
            Provider::Google => self.prefixes.is_empty(),
            _ => prefixes.is_subset(&self.prefixes),
        };
        let is_whole = is_ranged && (!ipv6 || self.prefixes.iter().any(is_assigned));
        standing((!is_kept).then_some(Refusal::Unsupported("its address ranges can grow and not shrink")), ready, is_whole)
    }
}

impl zirbana_accounts::Resource for Network {
    type Change<'input> = &'input NetworkSpec;
    type Request<'input> = &'input NetworkSpec;

    fn compare(found: &Observation<Self>, wanted: &&NetworkSpec, provider: Provider) -> Standing { found.observed.address_space(&wanted.prefixes, wanted.ipv6, provider, found.ready) }

    fn removal(found: &Observation<Self>) -> Standing { standing(None, true, found.observed.default) }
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

    fn compare(found: &Observation<Self>, wanted: &SubnetRequest<'_>, _: Provider) -> Standing {
        let held = [&found.location.region, &found.location.zone, &found.observed.location];
        let is_placed = wanted.location.is_none_or(|place| held.iter().all(|location| location.is_none()) || held.into_iter().flatten().any(|location| location == place));
        let is_ranged = found.observed.prefixes.contains(&wanted.prefix);
        let refusal = (!is_ranged).then_some("its address range cannot change").or((!is_placed).then_some("it is in another zone or region, which cannot change")).map(Refusal::Unsupported);
        standing(refusal, found.ready, !wanted.ipv6 || found.observed.assigns_ipv6)
    }

    fn removal(found: &Observation<Self>) -> Standing { standing(None, true, found.observed.default) }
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

    fn compare(found: &Observation<Self>, wanted: &PeeringRequest<'_>, _: Provider) -> Standing {
        let state = found.observed.state;
        standing(None, state != State::Deleting, state == State::Active || state == State::Pending && !wanted.accepts)
    }

    fn removal(found: &Observation<Self>) -> Standing { ending(found.observed.state, found.failure.as_ref()) }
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

    fn compare(found: &Observation<Self>, wanted: &NatGatewayRequest<'_>, provider: Provider) -> Standing {
        let held = &found.observed;
        let (is_active, is_left) = (held.state == State::Active, held.state == State::Stale);
        let is_around = |place: &Placement| place.network == wanted.network && place.subnet.as_deref().is_none_or(|subnet| subnet == wanted.subnet);
        let is_served = held.placements.iter().any(is_around) || held.placements.is_empty() && (!is_active || provider == Provider::Azure);
        let is_replaceable = provider == Provider::Google;
        let is_addressed = if is_replaceable { wanted.addresses.is_empty() || *wanted.addresses == held.addresses } else { wanted.addresses.is_subset(&held.addresses) };
        let is_other = !is_left && !is_served || is_active && !is_replaceable && !is_addressed;
        let refusal = is_other.then_some(Refusal::State("the NAT gateway belongs to another subnet or fixed address"));
        standing(refusal, is_active || is_left, !is_left && is_addressed && wanted.size.is_none_or(|size| held.size == Some(size)) && wanted.timeouts.or(held.timeouts) == held.timeouts)
    }

    fn removal(found: &Observation<Self>) -> Standing { ending(found.observed.state, found.failure.as_ref()) }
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
    pub members: Vec<&'input Machine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Machine {
    pub identity: Identity,
    pub zone: Option<String>,
}

impl zirbana_accounts::Resource for RouteTable {
    type Change<'input> = RouteTableRequest<'input>;
    type Request<'input> = RouteTableRequest<'input>;

    fn compare(found: &Observation<Self>, wanted: &RouteTableRequest<'_>, _: Provider) -> Standing {
        let table = &found.observed;
        let is_routed = |(destination, hop): (&IpNet, &Option<NextHop>)| match (table.at(*destination), hop) {
            (held, None) => held.is_none(),
            (held, Some(_)) => held.map_or(&table.inherited, |_| &table.routes).iter().any(|route| route.destination == *destination && route.ready && route.next_hop == *hop),
        };
        let is_kept = table.routes.iter().all(|route| !route.owned || wanted.routes.get(&route.destination) == Some(&route.next_hop));
        standing(None, found.ready, table.subnets.contains(wanted.subnet) && is_kept && wanted.routes.iter().all(is_routed))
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

    fn compare(found: &Observation<Self>, _: &IpForwardingRequest<'_>, _: Provider) -> Standing { standing(None, found.ready, found.observed.enabled) }

    fn removal(found: &Observation<Self>) -> Standing { standing(None, true, !found.observed.enabled) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn standing(refusal: Option<Refusal>, ready: bool, is_met: bool) -> Standing {
    match (refusal, ready, is_met) {
        (Some(refusal), ..) => Standing::Refused(refusal),
        (None, false, _) => Standing::Underway,
        (None, true, false) => Standing::Differs,
        (None, true, true) => Standing::Settled,
    }
}

const fn ending(state: State, failure: Option<&String>) -> Standing {
    match (state, failure) {
        (State::Deleting, Some(_)) => Standing::Settled,
        (State::Deleting, None) => Standing::Underway,
        _ => Standing::Differs,
    }
}

pub(crate) fn overlap(left: &IpNet, right: &IpNet) -> bool { left.contains(right) || right.contains(left) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use packet_filter::{Firewall, FirewallRequest, IngressRule, NativeRule, Ports, Protocol};
