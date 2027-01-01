use core::{iter, mem, net::Ipv4Addr, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use derive_more::{Deref, DerefMut};
use ipnet::IpNet;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use uuid::Uuid;
use zirbana_accounts::{Observation, ProviderError, Refusal, Supplier};
use zirbana_provisioning::graph::{Action, Interruption};
use zirbana_reachability::rules::{INTERNET, IngressRule, Protocol, overlap};

use crate::networks::Networks;
use crate::resources::{
    ExplicitRoutes, Firewall, FirewallRequest, InternetAccess, Ipv6Access, Ipv6Ranges, Machine, NatGateway, NatGatewayRequest, Network, NetworkCapabilities, NextHop, Reach, Resource, Subnet,
    SubnetRequest, TimeoutSeconds,
};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SPECIFICATIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSpec {
    pub owner: Uuid,
    #[serde(default)]
    pub origin: Origin = Origin::Create,
    #[serde(default)]
    pub prefixes: BTreeSet<IpNet> = BTreeSet::new(),
    #[serde(default)]
    pub ipv6: bool = false,
    #[serde(default)]
    pub subnets: BTreeMap<IpNet, SubnetSpec> = BTreeMap::new(),
    #[serde(default)]
    pub peers: BTreeSet<String> = BTreeSet::new(),
    #[serde(default)]
    pub ingress: Option<BTreeSet<IngressRule>> = None,
}

impl NetworkSpec {
    pub fn takes_over(&self, former: &IpNet) -> bool { !self.subnets.contains_key(former) && self.subnets.keys().any(|prefix| overlap(prefix, former)) }
    pub(crate) fn subnet_of(&self, machine: &str) -> Option<IpNet> { self.subnets.iter().filter(|(_, subnet)| subnet.machines.contains(machine)).map(|(prefix, _)| *prefix).exactly_one().ok() }
    fn ranges(&self) -> impl Iterator<Item = &IpNet> + Clone { self.prefixes.iter().chain(self.subnets.keys()) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubnetSpec {
    pub origin: Origin,
    pub location: Option<String>,
    pub ipv6: Option<Ipv6Access>,
    pub machines: BTreeSet<String>,
    pub routes: BTreeMap<IpNet, Option<String>>,
    pub nat: Option<NatSpec>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NatSpec {
    pub origin: Origin,
    pub uplink: Option<IpNet>,
    pub size: Option<NonZero<u64>>,
    pub addresses: BTreeSet<Ipv4Addr>,
    pub timeouts: TimeoutSeconds,
}

// --- [PARTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display("{part} of {network}")]
pub struct ResourceKey {
    pub part: Part,
    pub network: String,
}

impl ResourceKey {
    pub(crate) fn beside(&self, part: Part) -> Self { Self { part, network: self.network.clone() } }

    pub(crate) fn with_enclosed(&self, goal: Goal) -> impl Iterator<Item = Self> + use<> {
        let enclosed = match self.part {
            Part::Network => Some(Part::Firewall),
            Part::Subnet(prefix) => Some(Part::RouteTable(prefix)),
            Part::Firewall | Part::Ingress | Part::NatGateway(_) | Part::Peering(_) | Part::IpForwarding(_) | Part::RouteTable(_) => None,
        };
        enclosed.filter(|_| goal == Goal::Absent).map(|part| self.beside(part)).into_iter().chain([self.clone()])
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, strum::EnumTryAs, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Part {
    #[display("network")]
    Network,
    #[display("subnet {_0}")]
    Subnet(IpNet),
    #[display("firewall")]
    Firewall,
    #[display("ingress beyond the declared rules")]
    Ingress,
    #[display("NAT gateway for {_0}")]
    NatGateway(IpNet),
    #[display("peering with {_0}")]
    Peering(String),
    #[display("IP forwarding on {_0}")]
    IpForwarding(String),
    #[display("route table for {_0}")]
    RouteTable(IpNet),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "part", rename_all = "camelCase", deny_unknown_fields)]
pub enum PartSpec {
    Network { prefixes: BTreeSet<IpNet>, ipv6: bool },
    Subnet { location: Option<String>, ipv6: Option<Ipv6Access> },
    Firewall { ingress: BTreeSet<IngressRule> },
    NatGateway { uplink: Option<IpNet>, size: Option<NonZero<u64>>, addresses: BTreeSet<Ipv4Addr>, timeouts: TimeoutSeconds },
    RouteTable { routes: BTreeMap<IpNet, RouteTarget> },
    Peering,
    IpForwarding,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum RouteTarget {
    #[display("the internet gateway")]
    InternetGateway,
    #[display("the NAT gateway")]
    NatGateway,
    #[display("the peering with {_0}")]
    Peering(String),
    #[display("{_0}")]
    Machine(String),
}

impl RouteTarget {
    pub(crate) fn part(&self, subnet: IpNet) -> Part {
        match self {
            Self::InternetGateway => Part::Firewall,
            Self::NatGateway => Part::NatGateway(subnet),
            Self::Peering(peer) => Part::Peering(peer.clone()),
            Self::Machine(machine) => Part::IpForwarding(machine.clone()),
        }
    }
}

// --- [OBSERVATIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Goal {
    Declared,
    Released,
    Absent,
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Deref, DerefMut, schemars::JsonSchema)]
#[serde(transparent)]
#[schemars(with = "Vec<(ResourceKey, Observation<Resource>)>")]
pub struct Observed(#[serde_as(as = "Vec<(_, _)>")] pub(crate) BTreeMap<ResourceKey, Observation<Resource>>);

impl Observed {
    pub(crate) const NOTHING: &'static Self = &Self(BTreeMap::new());

    pub(crate) fn next_hop(&self, network: &str, subnet: IpNet, destination: IpNet, target: &RouteTarget) -> Option<NextHop> {
        let observation = self.get(&ResourceKey { part: target.part(subnet), network: network.to_owned() })?;
        match &observation.observed {
            Resource::Firewall(firewall) => firewall.internet_gateway.clone().map(NextHop::InternetGateway),
            Resource::NatGateway(_) => Some(NextHop::NatGateway(observation.identity.id.clone())),
            Resource::Peering(_) => Some(NextHop::Peering(observation.identity.id.clone())),
            Resource::IpForwarding(forwarding) if forwarding.enabled => {
                let reaches = |hop: &&NextHop| !matches!(hop, NextHop::Address(address) if address.is_ipv4() != destination.addr().is_ipv4());
                forwarding.next_hops.iter().find(reaches).cloned()
            }
            Resource::IpForwarding(_) | Resource::Network(_) | Resource::Subnet(_) | Resource::RouteTable(_) => None,
        }
    }
}

// --- [TOPOLOGY]

#[derive(Debug, Clone)]
pub(crate) struct Declared {
    pub account: Option<Arc<dyn Networks>> = None,
    pub capabilities: NetworkCapabilities,
    pub spec: NetworkSpec,
    pub closes: bool = false,
    pub peers: BTreeSet<String> = BTreeSet::new(),
    pub routes: BTreeMap<IpNet, Vec<(IpNet, Option<RouteTarget>)>> = BTreeMap::new(),
}

impl Declared {
    pub(crate) fn routes(&self, prefix: IpNet) -> &[(IpNet, Option<RouteTarget>)] { self.routes.get(&prefix).map_or_default(Vec::as_slice) }

    pub(crate) fn is_translated(&self, prefix: IpNet, range: IpNet) -> bool {
        let covers = |destination: &IpNet| destination.prefix_len() == 0 && (destination.contains(&range) || destination.contains(&prefix));
        self.routes(prefix).iter().any(|(destination, target)| covers(destination) && !matches!(target, None | Some(RouteTarget::InternetGateway)))
    }

    pub(crate) fn reaches_internet(&self) -> bool {
        let mut targets = self.routes.values().flatten().filter_map(|(_, target)| target.as_ref());
        self.capabilities.explicit_routes == ExplicitRoutes::All && targets.any(|target| matches!(target, RouteTarget::InternetGateway | RouteTarget::NatGateway))
    }

    fn internal_ranges(&self) -> impl Iterator<Item = IpNet> {
        let is_numbered = self.spec.subnets.values().any(|subnet| subnet.ipv6 == Some(Ipv6Access::Internal));
        let internal = if let Some(Ipv6Ranges::Internal { within }) = self.capabilities.ipv6 { Some(within) } else { None };
        self.spec.ranges().copied().chain(internal.filter(|_| is_numbered))
    }

    fn routed(&self, prefix: IpNet, subnet: &SubnetSpec, peers: &[(&String, &Self)]) -> Vec<(IpNet, Option<RouteTarget>)> {
        let explicit = self.capabilities.explicit_routes;
        let declared = subnet.routes.iter().map(|(destination, via)| (*destination, via.clone().map(RouteTarget::Machine)));
        let has_default = subnet.routes.keys().any(|destination| destination.prefix_len() == 0 && destination.contains(&prefix));
        let is_public = explicit == ExplicitRoutes::All && self.spec.ingress.is_some() && subnet.nat.is_none() && !has_default;
        let is_addressed = |range: &IpNet| range.contains(&prefix) || subnet.ipv6.is_some() && range.addr().is_ipv6();
        let public = INTERNET.into_iter().filter(|range| is_public && is_addressed(range) && !subnet.routes.contains_key(range)).map(|range| (range, Some(RouteTarget::InternetGateway)));
        let translated = subnet.nat.iter().filter(|_| explicit >= ExplicitRoutes::NatGateways).map(|_| (INTERNET[0], Some(RouteTarget::NatGateway)));
        let peered = peers.iter().filter(|_| explicit == ExplicitRoutes::All && !subnet.machines.is_empty()).flat_map(|(peer, remote)| {
            let used = remote.spec.subnets.iter().filter(|(_, neighbor)| !neighbor.machines.is_empty());
            used.map(move |(range, _)| (*range, Some(RouteTarget::Peering((*peer).clone()))))
        });
        declared.chain(public).chain(translated).chain(peered).collect()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Topology {
    pub(crate) networks: BTreeMap<String, Declared>,
    pub(crate) machines: BTreeMap<String, Machine>,
}

impl Topology {
    pub fn new(networks: impl IntoIterator<Item = (String, Arc<dyn Networks>, NetworkSpec)>, machines: BTreeMap<String, Machine>) -> Self {
        let networks = networks.into_iter().map(|(name, account, spec)| {
            let capabilities = Supplier::<Network>::capabilities(&*account);
            (name, Declared { account: Some(account), capabilities, spec, .. })
        });
        Self::resolved(networks, machines)
    }

    pub fn outline(networks: impl IntoIterator<Item = (String, NetworkCapabilities, NetworkSpec)>) -> Self {
        Self::resolved(networks.into_iter().map(|(name, capabilities, spec)| (name, Declared { capabilities, spec, .. })), BTreeMap::new())
    }

    pub fn with_parts(&self, parts: impl IntoIterator<Item = (ResourceKey, PartSpec)>) -> Self {
        let mut declared = self.clone();
        for (ResourceKey { part, network }, declaration) in parts {
            let Some(Declared { spec, routes: tables, .. }) = declared.networks.get_mut(&network) else { continue };
            match (part, declaration) {
                (Part::Network, PartSpec::Network { prefixes, ipv6 }) => (spec.prefixes, spec.ipv6) = (prefixes, ipv6),
                (Part::Subnet(prefix), PartSpec::Subnet { location, ipv6 }) => _ = spec.subnets.entry(prefix).and_modify(|subnet| (subnet.location, subnet.ipv6) = (location, ipv6)),
                (Part::NatGateway(prefix), PartSpec::NatGateway { uplink, size, addresses, timeouts }) =>
                    if let Some(nat) = spec.subnets.get_mut(&prefix).and_then(|subnet| subnet.nat.as_mut()) {
                        *nat = NatSpec { origin: mem::take(&mut nat.origin), uplink, size, addresses, timeouts };
                    },
                (Part::Firewall, PartSpec::Firewall { ingress }) => spec.ingress = Some(ingress),
                (Part::RouteTable(prefix), PartSpec::RouteTable { routes }) => tables.extend([(prefix, routes.into_iter().map(|(to, target)| (to, Some(target))).collect())]),
                _ => (),
            }
        }
        declared
    }

    pub fn supplier(&self, network: &str) -> Option<&dyn Networks> { self.networks.get(network)?.account.as_deref() }

    pub fn refusals(&self, name: &str) -> Vec<(ResourceKey, ProviderError)> {
        let Some((network, account)) = self.networks.get(name).zip(self.supplier(name)) else { return Vec::new() };
        let Declared { capabilities, spec, .. } = network;
        let ingress = spec.ingress.clone().unwrap_or_default();
        let enclosing = [
            (Part::Network, <dyn Supplier<Network>>::review(account, &spec)),
            (Part::Firewall, <dyn Supplier<Firewall>>::review(account, &FirewallRequest { owner: spec.owner, network: name, ingress, .. })),
        ];
        let enclosed = spec.subnets.iter().flat_map(|(&prefix, SubnetSpec { origin, location, ipv6, nat, .. })| {
            let made = (*origin == Origin::Create).then_some(SubnetRequest { network: name, prefix, ipv6: *ipv6, location: location.as_deref(), .. });
            let subnet = made.map(|request| (Part::Subnet(prefix), <dyn Supplier<Subnet>>::review(account, &request)));
            let gateway = nat.as_ref().map(|NatSpec { uplink, size, addresses, timeouts, .. }| {
                let request = NatGatewayRequest { network: name, subnet: name, zone: Some(name), uplink: uplink.map(|_| name), size: *size, addresses, timeouts: *timeouts };
                (Part::NatGateway(prefix), <dyn Supplier<NatGateway>>::review(account, &request))
            });
            iter::chain(subnet, gateway)
        });
        let reviewed = enclosing.into_iter().chain(enclosed).filter_map(|(part, review)| Some((part, review.err()?)));

        let invalid = |is_valid: bool, part: Part, reason: &'static str| (!is_valid).then_some((part, Refusal::Invalid(reason)));
        let is_unique = self.networks.values().filter(|other| other.spec.owner == spec.owner).count() == 1;
        let whole = [
            invalid(is_unique, Part::Network, "each network needs an owner of its own, by which it is found again"),
            (spec.ipv6 && capabilities.ipv6.is_none()).then_some((Part::Network, Refusal::Unsupported("the provider assigns no IPv6 range to a network"))),
        ];
        let subnets = spec.subnets.iter().flat_map(|(&prefix, subnet)| {
            let is_inside = subnet.origin != Origin::Create || spec.prefixes.is_empty() || spec.prefixes.iter().any(|range| range.contains(&prefix));
            let is_distinct = network.routes(prefix).iter().map(|(destination, _)| destination).all_unique();
            let comes_back = |(destination, via): (&IpNet, &Option<String>)| destination.prefix_len() == 0 && via.as_ref().is_some_and(|machine| subnet.machines.contains(machine));
            let leads_on = capabilities.exempts_next_hops || !subnet.routes.iter().any(comes_back);
            let leads_out = |uplink: IpNet| uplink.addr().is_ipv4() && spec.subnets.contains_key(&uplink) && !network.is_translated(uplink, uplink);
            let is_open = subnet.nat.as_ref().and_then(|nat| nat.uplink).is_none_or(leads_out);
            let rows = [
                invalid(is_inside, Part::Subnet(prefix), "a new subnet lies inside the ranges of its network"),
                invalid(is_distinct, Part::RouteTable(prefix), "two routes have one destination"),
                invalid(leads_on, Part::RouteTable(prefix), "a route leads to a machine inside the subnet, whose own traffic would come back to it"),
                invalid(is_open, Part::NatGateway(prefix), "its uplink has to be an IPv4 subnet of the network that leads to the internet by itself"),
                subnet.ipv6.and_then(|access| Some((Part::Subnet(prefix), Ipv6Ranges::fault(capabilities.ipv6, access, spec.ipv6)?))),
            ];
            let hops = subnet.routes.values().flatten();
            let unplaced = hops.filter_map(move |machine| invalid(spec.subnet_of(machine).is_some(), Part::IpForwarding(machine.clone()), "the machine must belong to one subnet of the network"));
            rows.into_iter().flatten().chain(unplaced)
        });
        let peers = spec.peers.iter().filter_map(|peer| {
            let remote = self.networks.get(peer).filter(|_| peer != name && self.supplier(peer).is_some_and(|remote| remote.provider() == account.provider()));
            let is_apart = remote.is_none_or(|remote| spec.ranges().cartesian_product(remote.spec.ranges()).all(|(local, other)| !overlap(local, other)));
            let reason = if is_apart { "a peering connects two networks of the topology at one provider" } else { "the ranges of peered networks overlap" };
            invalid(remote.is_some() && is_apart, Part::Peering(peer.clone()), reason)
        });
        let related = whole.into_iter().flatten().chain(subnets).chain(peers).chain(account.refusals(spec));
        let related = related.map(|(part, refusal)| {
            let refused = account.provider().refuse(format_args!("{part} of {name}"), refusal);
            (part, refused)
        });
        reviewed.chain(related).map(|(part, refused)| (ResourceKey { part, network: name.to_owned() }, refused)).collect()
    }

    pub(crate) fn require<'name>(&self, goal: Goal, networks: impl IntoIterator<Item = &'name String>) -> Result<(), ProviderError> {
        let mut refusals = networks.into_iter().filter(|_| goal == Goal::Declared).flat_map(|name| self.refusals(name));
        refusals.next().map_or(Ok(()), |(_, refused)| Err(refused))
    }

    pub fn spec(&self, network: &str) -> Option<&NetworkSpec> { self.networks.get(network).map(|network| &network.spec) }
    pub fn capabilities(&self, network: &str) -> Option<NetworkCapabilities> { self.networks.get(network).map(|network| network.capabilities) }

    pub fn keys(&self) -> BTreeSet<ResourceKey> {
        let declared = self.networks.iter().flat_map(|(name, network)| {
            let subnets = network.spec.subnets.iter().flat_map(move |(prefix, subnet)| {
                let table = (!network.routes(*prefix).is_empty()).then_some(Part::RouteTable(*prefix));
                let forwarding = subnet.routes.values().flatten().cloned().map(Part::IpForwarding);
                [Some(Part::Subnet(*prefix)), subnet.nat.as_ref().map(|_| Part::NatGateway(*prefix)), table].into_iter().flatten().chain(forwarding)
            });
            let has_firewall = network.spec.ingress.is_some();
            let ingress = has_firewall.then_some(Part::Firewall).into_iter().chain((has_firewall || network.closes).then_some(Part::Ingress));
            let parts = iter::once(Part::Network).chain(ingress).chain(network.peers.iter().cloned().map(Part::Peering)).chain(subnets);
            parts.map(move |part| ResourceKey { part, network: name.clone() })
        });
        declared.collect()
    }

    pub fn keys_of(&self, network: &str) -> impl Iterator<Item = ResourceKey> { self.keys().into_iter().filter(move |key| key.network == network) }

    pub fn interruption(&self, key: &ResourceKey, action: Action, observed: &Observed) -> Interruption {
        let capabilities = self.capabilities(&key.network).unwrap_or_default();
        let is_standing = |part: Part| observed.contains_key(&key.beside(part));
        let interrupts = match action {
            Action::Keep | Action::Check | Action::Read | Action::Adopt => false,
            Action::Replace | Action::Remove => true,
            Action::Create | Action::Update | Action::Run => match &key.part {
                Part::Network | Part::Subnet(_) => false,
                Part::NatGateway(prefix) | Part::RouteTable(prefix) => action != Action::Create || is_standing(Part::Subnet(*prefix)),
                Part::Peering(_) | Part::IpForwarding(_) => action != Action::Create,
                Part::Firewall => capabilities.firewall.denies_unlisted && is_standing(Part::Network),
                Part::Ingress => capabilities.firewall.ends_connections,
            },
        };
        if interrupts { Interruption::Connections } else { Interruption::None }
    }

    pub fn internet_access(&self, network: &str, observed: &Observed, operators: BTreeSet<IngressRule>) -> Option<InternetAccess> {
        let found = observed.get(&ResourceKey { part: Part::Firewall, network: network.to_owned() })?;
        let firewall = found.observed.try_as_firewall_ref()?;
        let subnets = self.networks.get(network)?.spec.subnets.keys();
        Some(InternetAccess { operators, desired: self.ingress(network).unwrap_or_default(), ready: found.is_ready() && firewall.covers(subnets), observed: firewall.clone() })
    }

    pub fn ingress(&self, network: &str) -> Option<BTreeSet<IngressRule>> {
        let rules = self.networks.get(network)?.spec.ingress.as_ref()?;
        Some(rules.iter().map(|rule| IngressRule { source: rule.source.trunc(), ..*rule }).chain(self.internal_ingress(network)).collect())
    }

    pub(crate) fn resolved(networks: impl IntoIterator<Item = (String, Declared)>, machines: BTreeMap<String, Machine>) -> Self {
        let networks = networks.into_iter().collect::<BTreeMap<_, _>>();
        let relations = networks.iter().map(|(name, network)| {
            let peers = networks.iter().filter(|(other, remote)| remote.spec.peers.contains(name) || network.spec.peers.contains(*other)).collect_vec();
            let routes = network.spec.subnets.iter().map(|(prefix, subnet)| (*prefix, network.routed(*prefix, subnet, &peers))).collect();
            (peers.iter().map(|(peer, _)| (*peer).clone()).collect(), routes)
        });
        let relations = relations.collect_vec();
        let networks = networks.into_iter().zip(relations).map(|((name, network), (peers, routes))| (name, Declared { peers, routes, ..network }));
        Self { networks: networks.collect(), machines }
    }

    pub(crate) fn internal_ingress(&self, network: &str) -> impl Iterator<Item = IngressRule> + use<> {
        let ranges = self.networks.get(network).into_iter().flat_map(|network| {
            let is_missing = |reach: Reach| network.capabilities.admits < reach;
            let peers = network.peers.iter().filter(|_| is_missing(Reach::Peers)).filter_map(|peer| self.networks.get(peer));
            iter::once(network).filter(|_| is_missing(Reach::Network)).chain(peers).flat_map(Declared::internal_ranges).collect_vec()
        });
        IpNet::aggregate(&ranges.collect_vec()).into_iter().map(|source| IngressRule { protocol: Protocol::Any, source })
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_provisioning::supplier::Origin;
