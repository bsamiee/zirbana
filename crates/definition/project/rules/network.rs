use core::iter;

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use zirbana_reachability::rules::{INTERNET, overlap};

use crate::cluster::{Cluster, Distribution, K3s, Kubernetes};
use crate::errors::{Refusal, Site, grouped, repeated};
use crate::machine::Machine;
use crate::network::{Mesh, Provider, StaticRoute, Subnet, Vpc, Wireguard, host_bits, overlapping};
use crate::reference::{Address, Id, Kind, Origin, Segment};
use crate::view::View;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(view: &View<'_>) -> Vec<Refusal> {
    let (site, environment, networks) = (view.site(), view.environment, view.rows::<Vpc>());
    let ranges = networks.clone().map(|(at, network)| {
        let ranges = at.rows("subnets", &network.subnets).map(|(at, subnet)| (at.key("cidr"), &subnet.cidr));
        (if let Some(Provider::Digitalocean(team)) = &network.provider { Ok(&team.credential) } else { Err(at) }, ranges)
    });
    let overlapped = grouped::<_, _, Vec<_>>(ranges).into_values().flat_map(overlapping);
    let peerings = networks.flat_map(|(at, network)| network.peers.iter().map(move |peer| (((&network.id).min(peer), (&network.id).max(peer)), at.key("peers"))));
    let peered = repeated(peerings, |(network, peer)| format!("`{network}` and `{peer}` peer already. Declare a peering at one of them"));
    let installed = view.rows::<Cluster>().filter_map(|(at, cluster)| Some((at.key("distribution").case(&cluster.distribution), cluster.k3s()?)));
    let installed = repeated(installed.flat_map(|(at, k3s)| k3s.sites(&at).collect_vec()), |machine| format!("`{machine}` is a member already. One machine takes one role in one cluster"));
    let operators = site.rows("operators", &environment.operators).filter_map(|(at, range)| Some(at.refuse(host_bits(range)?)));
    let mesh = view.mesh().map_or_default(|mesh| mesh.check(&environment.mesh.as_ref().map_or_else(|| Site::from(Segment::Backend), |_| site.clone()).key("mesh"), view));
    operators.chain(overlapped).chain(peered).chain(installed).chain(mesh).collect()
}

impl View<'_> {
    fn crossed(&self, at: &Site, range: &IpNet) -> Vec<Refusal> {
        let blocks = self.rows::<Vpc>().flat_map(|(at, network)| at.rows("blocks", &network.blocks).map(move |(at, block)| (at, network, block)));
        let crossed = blocks.filter(|(.., block)| overlap(block, range));
        crossed.map(|(other, network, block)| at.clone().refuse(format!("`{range}` overlaps `{block}` of `{}`, which machines reach directly", network.id)).beside(other)).collect()
    }
}

// --- [NETWORKS]

impl Vpc {
    pub(crate) fn check(&self, at: &Site, view: &View<'_>) -> Vec<Refusal> {
        let (Self { id, blocks, ipv6, subnets, peers, operators, provider, origin, .. }, environment) = (self, view.environment);
        let is_supplied = *ipv6 || origin.id().is_some() || subnets.iter().any(|subnet| subnet.origin.id().is_some() || subnet.ipv6.is_some() || subnet.nat.is_some());
        let unprovided = (provider.is_none() && is_supplied).then(|| "native IDs, IPv6 ranges and NAT gateways come from a provider. State it as `provider`".to_owned());
        let ranges = at.rows("blocks", blocks);
        let spelled = at.rows("operators", operators).chain(ranges.clone()).filter_map(|(at, range)| Some(at.refuse(host_bits(range)?)));

        let (exposed, sources) = (environment.public_ssh(self).collect_vec(), environment.operator_ranges(self));
        let manages_ingress = provider.is_some() && *origin == Origin::Create;
        let unopened = match (manages_ingress, operators.as_slice(), sources, exposed.as_slice()) {
            (false, [_, ..], ..) if !environment.members(self, None).any(|machine| machine.upkeep.firewall) =>
                Some("no managed firewall uses these ranges. Enable `upkeep.firewall` on an attached machine or omit `operators`".to_owned()),
            (true, _, [], [(machine, _), ..]) => Some(format!("`{}` takes SSH at a public address. State the source ranges that reach it, such as `203.0.113.0/24`", machine.id)),
            _ => None,
        };
        let is_narrowed = manages_ingress && !sources.is_empty() && IpNet::aggregate(&sources.to_vec()) != INTERNET;
        let public_ports = environment.ingress_ports(self, view.public_ingress());
        let clashing = exposed.iter().filter(|(_, port)| is_narrowed && public_ports.clone().any(|open| open == port.get())).map(|(machine, port)| {
            let reason = format!("public routes open TCP port {port} on `{id}` to every IPv4 and IPv6 address, and its `operators` name fewer. Use another port for SSH");
            Site::from(machine.declaration()).keys(&["connection", "port"]).refuse(reason)
        });

        let peerings = peers.iter().filter_map(|peer| self.unpeerable(peer, view)).map(|reason| at.key("peers").refuse(reason));
        let within = at.rows("subnets", subnets).flat_map(|(at, subnet)| subnet.check(self, &at, view));
        at.faults([(&["provider"], unprovided), (&["operators"], unopened)]).chain(spelled).chain(overlapping(ranges)).chain(clashing).chain(peerings).chain(within).collect()
    }

    fn unpeerable(&self, peer: &Id<{ Kind::Network }>, view: &View<'_>) -> Option<String> {
        let remote = match view.usable(peer) {
            _ if self.id == *peer => return Some(format!("`{peer}` cannot peer with itself")),
            Err(reason) => return Some(reason),
            Ok(remote) => remote,
        };
        match (&self.provider, &remote.provider) {
            (Some(Provider::Digitalocean(own)), Some(Provider::Digitalocean(other))) if own.credential != other.credential =>
                Some(format!("DigitalOcean peers networks of one account, and `{}` and `{peer}` state different credentials", self.id)),
            (Some(_), Some(_)) => None,
            (None, _) | (_, None) => Some(format!("a peering needs a `provider` in `{}` and in `{peer}`", self.id)),
        }
    }
}

// --- [SUBNETS]

impl Subnet {
    fn check(&self, network: &Vpc, at: &Site, view: &View<'_>) -> Vec<Refusal> {
        let (Self { cidr, machines, location, ipv6, routes, nat, .. }, provider) = (self, network.provider.as_ref());

        let outside = network.blocks.iter().all(|block| !block.contains(cidr)).then(|| format!("`{cidr}` is outside the blocks of `{}`", network.id));
        let misplaced = provider.and_then(|supplier| supplier.misplaced(self));
        let doubled = routes.iter().find(|route| route.to == INTERNET[0]);
        let doubled = doubled.map(|route| format!("the subnet routes `{}` through `{}` already. State that route or the gateway", route.to, route.via));
        let untranslated = cidr.addr().is_ipv6().then(|| format!("a NAT gateway translates IPv4, and `{cidr}` is IPv6"));
        let gateway = nat.as_ref().and(untranslated.or(doubled));
        let faults = at.faults([(&["cidr"], host_bits(cidr)), (&["cidr"], outside), (&["location"], misplaced), (&["nat"], gateway)]);

        let list = at.key("machines");
        let absent = machines.iter().filter_map(|reference| Some(list.clone().refuse(view.lacks(reference)?)));
        let supplied = provider.into_iter().flat_map(|supplier| self.attached(network, view).map(move |machine| (supplier, machine)));
        let members = supplied.flat_map(|(supplier, machine)| {
            let (declared, is_hosted) = (machine.declaration(), supplier.hosts(&machine.capacity));
            let zoned = location.as_ref().zip(machine.capacity.provider_scope().and_then(|held| held.zone)).filter(|(place, zone)| !supplier.reaches(place, zone));
            let zoned = zoned.map(|(place, zone)| format!("`{declared}` is in `{zone}`, and the subnet in `{place}`"));
            let apart = (!is_hosted).then(|| format!("`{declared}` is at another provider, account or region than `{}`", network.id)).or(zoned);
            let hosting = view.environment.subnets_for(machine).find(|(other, _)| is_hosted && other.provider.as_ref().is_some_and(|supplier| supplier.hosts(&machine.capacity)));
            let shared = hosting.filter(|(other, held)| (&other.id, held.cidr) != (&network.id, *cidr)).map(|(other, held)| {
                let earlier = Site::from(Address::from(&other.id).child(Segment::Subnet(held.cidr))).key("machines");
                list.clone().refuse(format!("`{declared}` is in another subnet already, and a provider's machine joins one")).beside(earlier)
            });
            let duplicate = machine.launch().filter(|_| is_hosted).and_then(|launch| launch.network).map(|named| {
                let reason = format!("`{declared}` launches in `{named}`, and `{}` lists it in `{cidr}`. State one of the two", network.id);
                list.clone().refuse(reason).beside(Site::from(declared.clone()).key("capacity"))
            });
            apart.map(|reason| list.clone().refuse(reason)).into_iter().chain(shared).chain(duplicate)
        });

        let rows = at.rows("routes", routes);
        let twice = repeated(rows.clone().map(|(at, route)| (route.to.trunc(), at)), |to| format!("`{to}` is routed already"));
        let taken = |to: IpNet| match provider {
            _ if to.addr().is_ipv4() != cidr.addr().is_ipv4() && !(ipv6.is_some() && to.addr().is_ipv6()) => Some(format!("`{to}` has another address family than `{cidr}`")),
            _ if cidr.contains(&to) => Some(format!("`{to}` is inside `{cidr}`, whose machines reach each other directly")),
            Some(Provider::Google(_)) => {
                let connected = view.environment.networks.iter().filter(|other| other.id == network.id || network.is_peered_with(other)).flat_map(|other| &other.subnets);
                let holder = connected.map(|held| held.cidr).find(|held| held.contains(&to))?;
                Some(format!("`{to}` is inside subnet `{holder}`, where Google Cloud takes no static route"))
            }
            Some(Provider::Aws(_)) if network.origin == Origin::Create => {
                let within = network.blocks.iter().any(|block| block.contains(&to) && block.trunc() != to);
                let is_partial = within && network.subnets.iter().all(|held| held.cidr.trunc() != to);
                is_partial.then(|| format!("inside its network AWS routes a whole subnet alone, and `{to}` is none of `{}`", network.id))
            }
            _ => None,
        };
        let is_within = matches!(provider, None | Some(Provider::Digitalocean(_)));
        let unreached = |via: &Id<{ Kind::Machine }>| {
            let is_reached = view.find(via).into_iter().flat_map(|via| view.environment.subnets_for(via)).any(|(of, held)| of.id == network.id && (held.cidr == *cidr) == is_within);
            let place = if is_within { "stands in the subnet" } else { "stands in another subnet of the network than the one" };
            (!is_reached).then(|| format!("`{via}` cannot route for `{cidr}`. A next hop in `{}` {place} it routes for", network.id))
        };
        let routed = rows.flat_map(|(at, StaticRoute { to, via })| at.faults([(&["to"], taken(to.trunc())), (&["to"], host_bits(to)), (&["via"], unreached(via))]));
        faults.chain(absent).chain(members).chain(routed).chain(twice).collect()
    }

    fn attached<'document>(&self, network: &'document Vpc, view: &View<'document>) -> impl Iterator<Item = &'document Machine> {
        view.environment.members(network, Some(self.cidr)).unique_by(|machine| machine.declaration())
    }
}

// --- [MESH]

impl Mesh {
    fn check(&self, at: &Site, view: &View<'_>) -> Vec<Refusal> {
        match self {
            Self::Tailscale(_) | Self::Netbird(_) => Vec::new(),
            Self::Wireguard(Wireguard { range, relay, .. }) => {
                let at = &at.case(self);
                let machines = view.list::<Machine>().len();
                let unfit = range.and_then(|range| match range.hosts().count() {
                    _ if range != range.trunc() => host_bits(&range.into()),
                    _ if !range.network().is_private() || !range.broadcast().is_private() => Some(format!("`{range}` is no private range. Use one such as `10.77.0.0/24`")),
                    hosts if hosts < machines => Some(format!("`{range}` has {hosts} addresses, and `{}` has {machines} machines", view.environment.id)),
                    _ => None,
                });
                let taken = range.iter().flat_map(|range| view.crossed(&at.key("range"), &(*range).into()));
                at.faults([(&["range"], unfit), (&["relay"], relay.as_ref().and_then(|relay| view.usable(relay).err()))]).chain(taken).collect()
            }
        }
    }
}

// --- [CLUSTERS]

impl Cluster {
    pub(crate) fn check(&self, at: &Site, view: &View<'_>) -> Vec<Refusal> {
        let at = at.key("distribution").case(&self.distribution);
        match &self.distribution {
            Distribution::Kubernetes(Kubernetes { egress, .. }) => at.rows("egress", egress).filter_map(|(at, range)| Some(at.refuse(host_bits(range)?))).collect(),
            Distribution::K3s(k3s @ K3s { servers, pods, services, .. }) => {
                let count = servers.len().get();
                let even = count.is_multiple_of(2).then(|| format!("{count} servers keep their quorum through no more losses than {} do. State an odd number", count - 1));
                let shared = overlap(&(*pods).into(), &(*services).into()).then(|| format!("`{services}` overlaps `{pods}` of the pods"));
                let absent = k3s.sites(&at).filter_map(|(machine, at)| Some(at.refuse(view.server(machine).err()?)));
                let mesh = if let Some(Mesh::Wireguard(Wireguard { range, .. })) = view.mesh() { range.map(IpNet::from) } else { None };
                let ranges = [("pods", *pods), ("services", *services)].map(|(field, range): (_, Ipv4Net)| (at.key(field), IpNet::from(range)));
                let ranged = ranges.into_iter().flat_map(|(at, range)| {
                    let meshed = mesh.filter(|mesh| overlap(mesh, &range)).map(|mesh| format!("`{range}` overlaps `{mesh}`, in which the mesh numbers the members"));
                    let crossed = view.crossed(&at, &range).into_iter();
                    crossed.chain(iter::chain(meshed, host_bits(&range)).map(move |reason| at.clone().refuse(reason)))
                });
                at.faults([(&["servers"], even), (&["services"], shared)]).chain(absent).chain(ranged).collect()
            }
        }
    }
}

impl K3s {
    fn sites(&self, at: &Site) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, Site)> { at.rows("servers", &self.servers).chain(at.rows("agents", &self.agents)).map(|(at, machine)| (machine, at)) }
}
