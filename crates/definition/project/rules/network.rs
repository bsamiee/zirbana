use core::{iter, mem::discriminant};

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;

use crate::cluster::{Cluster, Distribution, K3s, Kubernetes};
use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject, grouped, repeated};
use crate::machine::{Machine, MachineReference};
use crate::network::{GatewayLimits, INTERNET, Ipv6Access, Limits, Mesh, Nat, Provider, StaticRoute, Subnet, Vpc, Wireguard, host_bits, overlap, overlapping};
use crate::reference::{Id, Kind, Origin};
use crate::values::View;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(view: View<'_>, environment: &Environment) -> Vec<Refusal> {
    let (site, networks) = (view.site(), view.rows::<Vpc>());
    let ranges = networks.clone().map(|(at, network)| {
        let ranges = at.rows("subnets", &network.subnets).map(|(at, subnet)| (at.key("cidr"), &subnet.cidr));
        let account = network.provider.as_ref().filter(|provider| provider.limits().spans_account).map(Provider::credential_scope);
        ((account.is_none().then_some(at), account), ranges)
    });
    let overlapped = grouped::<_, _, Vec<_>>(ranges).into_values().flat_map(overlapping);
    let members = networks.clone().flat_map(|(at, network)| {
        at.rows("subnets", &network.subnets).flat_map(move |(at, subnet)| {
            let attached = subnet.attached(view).filter(move |machine| network.provider.as_ref().is_some_and(|provider| provider.hosts(&machine.capacity)));
            attached.map(move |machine| (machine.declaration(), at.key("machines")))
        })
    });
    let shared = repeated(members, |declared| format!("`{declared}` is in another subnet already, and a provider's machine joins one"));
    let peerings = networks.flat_map(|(at, network)| network.peers.iter().map(move |peer| (((&network.id).min(peer), (&network.id).max(peer)), at.key("peers"))));
    let peered = repeated(peerings, |(network, peer)| format!("`{network}` and `{peer}` peer already. Declare a peering at one of them"));
    let installed = view.rows::<Cluster>().filter_map(|(at, cluster)| Some((at.keys(&["distribution", "k3s"]), cluster.k3s()?)));
    let installed = repeated(installed.flat_map(|(at, k3s)| k3s.sites(&at).collect_vec()), |machine| format!("`{machine}` is a member already. One machine takes one role in one cluster"));
    let operators = site.rows("operators", &environment.operators).filter_map(|(at, range)| Some(at.refuse(host_bits(range)?)));
    let mesh = view.mesh().map_or_default(|mesh| mesh.check(&environment.mesh.as_ref().map_or_else(|| Site::from(Subject::Backend), |_| site.clone()).key("mesh"), view));
    operators.chain(overlapped).chain(shared).chain(peered).chain(installed).chain(mesh).collect()
}

// --- [NETWORKS]

impl Vpc {
    pub(crate) fn check(&self, at: &Site, view: View<'_>) -> Vec<Refusal> {
        let Some(environment) = view.environment else { return Vec::new() };
        let Self { id, blocks, ipv6, subnets, peers, operators, provider, origin, .. } = self;
        let is_new = *origin == Origin::Create;
        let is_native = iter::once(origin).chain(subnets.iter().map(|subnet| &subnet.origin)).any(|held| held.id().is_some());
        let unowned = (provider.is_none() && is_native).then(|| "a native ID needs the provider that issued it".to_owned());
        let unpicked =
            (*ipv6 && !provider.as_ref().is_some_and(|provider| provider.limits().picks_ipv6)).then(|| "AWS and Google Cloud alone pick an IPv6 range for a network. Leave it out".to_owned());
        let ranges = at.rows("blocks", blocks);
        let unfit = |(at, block): (Site, &IpNet)| {
            let reason = match provider.as_ref()? {
                Provider::Aws(_) if block.addr().is_ipv6() => format!("AWS creates a VPC of IPv4 blocks alone, and `{block}` is IPv6. State `ipv6` for a range that AWS picks"),
                supplier => supplier.unfit(block)?,
            };
            Some(at.refuse(reason))
        };
        let unfit = match provider {
            Some(Provider::Aws(_)) if is_new => ranges.clone().filter_map(unfit).collect(),
            Some(Provider::Digitalocean(_)) if is_new && subnets.is_empty() => ranges.clone().map(unfit).collect::<Option<Vec<_>>>().unwrap_or_default(),
            _ => Vec::new(),
        };
        let unaddressed = provider.as_ref().map(Provider::limits).filter(|limits| is_new && limits.ranges.needs_ipv4 && blocks.iter().all(|block| block.addr().is_ipv6()));
        let unaddressed = unaddressed.map(|Limits { name, .. }| format!("a new network at {name} needs an IPv4 range, also beside an IPv6 one. Add one, such as `10.0.0.0/16`"));
        let incompatible = ranges.clone().enumerate().filter(|_| is_new).filter_map(|(index, (at, block))| {
            let mut apart = ranges.clone().take(index).filter(|(_, held)| !overlap(held, block));
            let (earlier, reason) = apart.find_map(|(earlier, held)| Some((earlier, provider.as_ref()?.incompatible(held, block)?)))?;
            Some(at.refuse(reason).beside(earlier))
        });
        let incompatible = incompatible.collect_vec();
        let spelled = at.rows("operators", operators).chain(ranges.clone()).filter_map(|(at, range)| Some(at.refuse(host_bits(range)?)));

        let (exposed, sources) = (environment.public_ssh(self).collect_vec(), environment.operator_ranges(Some(self)));
        let manages_ingress = provider.is_some() && is_new;
        let unopened = match (manages_ingress, operators.as_slice(), sources, exposed.as_slice()) {
            (false, [_, ..], ..) if !environment.members(self).any(|machine| machine.upkeep.firewall) =>
                Some("no managed firewall uses these ranges. Enable `upkeep.firewall` on an attached machine or omit `operators`".to_owned()),
            (true, _, [], [(machine, _), ..]) => Some(format!("`{}` takes SSH at a public address. State the source ranges that reach it, such as `203.0.113.0/24`", machine.id)),
            _ => None,
        };
        let is_narrowed = manages_ingress && !sources.is_empty() && IpNet::aggregate(&sources.to_vec()) != INTERNET;
        let (routes, _) = view.addressed_routes();
        let public_ports = environment.ingress_ports(self, environment.public_ingress(routes.iter().map(|(_, route)| route)));
        let clashing = exposed.iter().filter(|(_, port)| is_narrowed && public_ports.clone().any(|open| open == port.get())).map(|(machine, port)| {
            let reason = format!("public routes open TCP port {port} on `{id}` to every IPv4 and IPv6 address, and its `operators` name fewer. Use another port for SSH");
            Site::from(machine.declaration()).keys(&["connection", "port"]).refuse(reason)
        });

        let peerings = peers.iter().flat_map(|peer| self.peering_conflicts(peer, view)).map(|reason| at.key("peers").refuse(reason));
        let within = at.rows("subnets", subnets).flat_map(|(at, subnet)| subnet.check(self, &at, view, environment));
        let faults = at.faults([(&["provider"], unowned), (&["blocks"], unaddressed), (&["ipv6"], unpicked), (&["operators"], unopened)]);
        faults.chain(spelled).chain(unfit).chain(incompatible).chain(overlapping(ranges)).chain(clashing).chain(peerings).chain(within).collect()
    }

    fn peering_conflicts(&self, peer: &Id<{ Kind::Network }>, view: View<'_>) -> Vec<String> {
        let remote = match view.usable(peer) {
            _ if self.id == *peer => return vec![format!("`{peer}` cannot peer with itself")],
            Err(reason) => return vec![reason],
            Ok(remote) => remote,
        };
        let (near, far) = (&self.id, &remote.id);
        let apart = match (&self.provider, &remote.provider) {
            (Some(own), Some(other)) if discriminant(own) != discriminant(other) => Some(format!("`{near}` and `{far}` are at different providers")),
            (Some(own), Some(other)) => (own.limits().spans_account && own.credential_scope() != other.credential_scope())
                .then(|| format!("{} peers networks of one account, and `{near}` and `{far}` state different credentials", own.limits().name)),
            (None, _) | (_, None) => Some(format!("a peering needs a `provider` in `{near}` and in `{far}`")),
        };
        let shared = self.blocks.iter().cartesian_product(&remote.blocks).filter(|(own, other)| overlap(own, other));
        apart.into_iter().chain(shared.map(|(own, other)| format!("`{own}` overlaps `{other}` of `{far}`"))).collect()
    }
}

// --- [SUBNETS]

impl Subnet {
    fn attached<'document>(&self, view: View<'document>) -> impl Iterator<Item = &'document Machine> {
        self.machines.iter().filter_map(move |reference| match reference {
            MachineReference::Machine(id) => view.find::<Machine>(id).filter(|machine| machine.is_permanent()),
            MachineReference::Pool(_) => view.list::<Machine>().iter().find(|machine| reference.includes(machine)),
        })
    }

    fn check(&self, network: &Vpc, at: &Site, view: View<'_>, environment: &Environment) -> Vec<Refusal> {
        let (Self { cidr, machines, location, ipv6, routes, origin, .. }, provider) = (self, network.provider.as_ref());

        // --- [RANGE]

        let outside = network.blocks.iter().all(|block| !block.contains(cidr)).then(|| format!("`{cidr}` is outside the blocks of `{}`", network.id));
        let unfit = provider.filter(|_| *origin == Origin::Create).and_then(|supplier| supplier.unfit(cidr));
        let misplaced = provider.and_then(|supplier| supplier.misplaced(self));
        let unshared = (!network.ipv6).then(|| format!("`{}` has no IPv6 range to take a part of. State `ipv6` there too", network.id));
        let unnumbered = ipv6.and_then(|access| match (provider, access) {
            _ if cidr.addr().is_ipv6() => Some(format!("`{cidr}` is an IPv6 range already")),
            (Some(Provider::Aws(_)), Ipv6Access::Internal) => Some("the IPv6 addresses of AWS are public. State `external`".to_owned()),
            (Some(Provider::Aws(_)), Ipv6Access::External) | (Some(Provider::Google(_)), Ipv6Access::Internal) => unshared,
            (Some(Provider::Google(_)), Ipv6Access::External) => None,
            (None | Some(Provider::Azure(_) | Provider::Digitalocean(_)), _) => Some("AWS and Google Cloud alone give a subnet an IPv6 range. Leave it out".to_owned()),
        });
        let faults = at.faults([(&["cidr"], host_bits(cidr)), (&["cidr"], outside), (&["cidr"], unfit), (&["location"], misplaced), (&["ipv6"], unnumbered)]);

        // --- [MEMBERS]

        let list = at.key("machines");
        let absent = machines.iter().filter_map(|reference| match reference {
            MachineReference::Machine(id) if view.find::<Machine>(id).is_some_and(|machine| !machine.is_permanent()) => None,
            MachineReference::Machine(_) | MachineReference::Pool(_) => Some(list.clone().refuse(view.lacks(reference)?)),
        });
        let members = self.attached(view).flat_map(|machine| {
            let (declared, capacity) = (machine.declaration(), &machine.capacity);
            let (apart, launched) = match provider {
                None => (None, None),
                Some(supplier) if !supplier.hosts(capacity) => (Some(format!("`{declared}` is at another provider, account or region than `{}`", network.id)), None),
                Some(supplier) => {
                    let zoned = location.as_ref().zip(capacity.provider_scope().and_then(|held| held.location.zone())).filter(|(place, zone)| !supplier.reaches(place, zone));
                    (zoned.map(|(place, zone)| format!("`{declared}` is in `{zone}`, and the subnet in `{place}`")), capacity.launch_subnet())
                }
            };
            let duplicate = launched.map(|named| {
                let reason = format!("`{declared}` launches in subnet `{named}`, and `{}` lists it in `{cidr}`. State one of the two", network.id);
                list.clone().refuse(reason).beside(Site::from(declared.clone()).key("capacity"))
            });
            apart.map(|reason| list.clone().refuse(reason)).into_iter().chain(duplicate)
        });

        // --- [ROUTES]

        let rows = at.rows("routes", routes);
        let twice = repeated(rows.clone().map(|(at, route)| (route.to.trunc(), at)), |to| format!("`{to}` is routed already"));
        let taken = |to: IpNet| match provider {
            _ if to.addr().is_ipv4() != cidr.addr().is_ipv4() && !(ipv6.is_some() && to.addr().is_ipv6()) => Some(format!("`{to}` has another address family than `{cidr}`")),
            _ if cidr.contains(&to) => Some(format!("`{to}` is inside `{cidr}`, whose machines reach each other directly")),
            Some(Provider::Google(_)) => {
                let connected = environment.networks.iter().filter(|other| other.id == network.id || network.is_peered_with(other)).flat_map(|other| &other.subnets);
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
        let is_within = provider.is_none_or(|provider| provider.limits().routes_within_subnet);
        let unreached = |via: &Id<{ Kind::Machine }>| {
            let is_reached = network.subnets.iter().any(|held| (held.cidr == *cidr) == is_within && held.contains(via));
            let place = if is_within { "stands in the subnet" } else { "stands in another subnet of the network than the one" };
            (!is_reached).then(|| format!("`{via}` cannot route for `{cidr}`. A next hop in `{}` {place} it routes for", network.id))
        };
        let routed = rows.flat_map(|(at, StaticRoute { to, via })| at.faults([(&["to"], taken(to.trunc())), (&["to"], host_bits(to)), (&["via"], unreached(via))]));
        let gateway = self.nat.iter().flat_map(|nat| nat.check(&at.key("nat"), self, network));
        faults.chain(absent).chain(members).chain(routed).chain(twice).chain(gateway).collect()
    }
}

impl Nat {
    fn check(&self, at: &Site, subnet: &Subnet, network: &Vpc) -> impl Iterator<Item = Refusal> + use<> {
        let (Self { uplink, size, addresses, origin, .. }, cidr, [everywhere, _]) = (self, &subnet.cidr, INTERNET);
        let untranslated = cidr.addr().is_ipv6().then(|| format!("a NAT gateway translates IPv4, and `{cidr}` is IPv6"));
        let routed = subnet.routes.iter().find(|route| route.to == everywhere);
        let routed = routed.map(|route| format!("the subnet routes `{everywhere}` through `{}` already. State that route or the gateway", route.via));
        let is_open = |range: &IpNet| {
            let mut open = network.subnets.iter().filter(|held| held.nat.is_none() && held.routes.iter().all(|route| route.to != everywhere));
            range.addr().is_ipv4() && open.any(|held| held.cidr == *range)
        };
        let unprovided = network.provider.is_none().then(|| format!("a NAT gateway needs a `provider` in `{}`", network.id));
        let limited = network.provider.as_ref().map(Provider::limits).map(|Limits { name, gateways: GatewayLimits { has_sizes, has_uplinks, addresses: most, new_addresses }, .. }| {
            let (is_new, most) = match origin {
                Origin::Create => (true, new_addresses.min(most)),
                Origin::Existing(_) | Origin::Adopt { .. } => (false, most),
            };
            let unmoved = uplink.filter(|_| !has_uplinks).map(|_| format!("{name} has no NAT gateway in another subnet. Leave it out"));
            let unplaced = uplink.filter(|range| !is_open(range)).map(|range| format!("`{range}` is no IPv4 subnet of `{}` with its own way to the internet", network.id));
            let unsized_new = (is_new && has_sizes && size.is_none()).then(|| format!("{name} needs a size for a new NAT gateway"));
            let oversized = size.filter(|_| !has_sizes).map(|_| format!("{name} has no sizes of NAT gateways. Leave it out"));
            let crowded = (addresses.len() > most).then(|| format!("a NAT gateway of {name} takes at most {most} of these {} addresses", addresses.len()));
            at.faults([(&["uplink"], unmoved.or(unplaced)), (&["size"], unsized_new.or(oversized)), (&["addresses"], crowded)])
        });
        at.faults([(&[], unprovided), (&[], untranslated), (&[], routed)]).chain(limited.into_iter().flatten())
    }
}

// --- [MESH]

impl Mesh {
    fn check(&self, at: &Site, view: View<'_>) -> Vec<Refusal> {
        match self {
            Self::Tailscale(_) | Self::Netbird(_) => Vec::new(),
            Self::Wireguard(Wireguard { range, relay, .. }) => {
                let at = &at.key("wireguard.network");
                let machines = view.list::<Machine>().len();
                let unfit = range.and_then(|range| match range.hosts().count() {
                    _ if range != range.trunc() => host_bits(&range.into()),
                    _ if !range.network().is_private() || !range.broadcast().is_private() => Some(format!("`{range}` is no private range. Use one such as `10.77.0.0/24`")),
                    hosts if hosts < machines => Some(format!("`{range}` has {hosts} addresses, and {} has {machines} machines", view.site().subject)),
                    _ => None,
                });
                let taken = range.iter().flat_map(|range| {
                    let shared = view.blocks().filter(move |(.., block)| overlap(block, &(*range).into()));
                    shared.map(move |(other, network, block)| {
                        at.key("range").refuse(format!("`{range}` overlaps `{block}` of `{}`, which its machines reach without the mesh", network.id)).beside(other)
                    })
                });
                at.faults([(&["range"], unfit), (&["relay"], relay.as_ref().and_then(|relay| view.usable(relay).err()))]).chain(taken).collect()
            }
        }
    }
}

impl<'document> View<'document> {
    fn blocks(self) -> impl Iterator<Item = (Site, &'document Vpc, &'document IpNet)> {
        self.rows::<Vpc>().flat_map(|(at, network)| at.rows("blocks", &network.blocks).map(move |(at, block)| (at, network, block)))
    }
}

// --- [CLUSTERS]

impl K3s {
    fn sites(&self, at: &Site) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, Site)> { at.rows("servers", &self.servers).chain(at.rows("agents", &self.agents)).map(|(at, machine)| (machine, at)) }
}

impl Cluster {
    pub(crate) fn check(&self, at: &Site, view: View<'_>) -> Vec<Refusal> {
        match &self.distribution {
            Distribution::Kubernetes(Kubernetes { egress, .. }) =>
                at.keys(&["distribution", "kubernetes"]).rows("egress", egress).filter_map(|(at, range)| Some(at.refuse(host_bits(range)?))).collect(),
            Distribution::K3s(k3s @ K3s { servers, pods, services, .. }) => {
                let (at, count) = (at.keys(&["distribution", "k3s"]), servers.len().get());
                let even = count.is_multiple_of(2).then(|| format!("{count} servers keep their quorum through no more losses than {} do. State an odd number", count - 1));
                let shared = overlap(&(*pods).into(), &(*services).into()).then(|| format!("`{services}` overlaps `{pods}` of the pods"));
                let absent = k3s.sites(&at).filter_map(|(machine, at)| Some(at.refuse(view.server(machine).err()?)));
                let mesh = if let Some(Mesh::Wireguard(Wireguard { range: Some(range), .. })) = view.mesh() { Some((None, IpNet::from(*range))) } else { None };
                let blocks = view.blocks().map(|(at, _, block)| (Some(at), *block)).chain(mesh).collect_vec();
                let ranges = [("pods", *pods), ("services", *services)].map(|(field, range): (_, Ipv4Net)| (at.key(field), IpNet::from(range)));
                let ranged = ranges.iter().flat_map(|(at, range)| {
                    let taken = blocks.iter().filter(move |(_, block)| overlap(block, range)).map(move |(other, block)| {
                        let refusal = at.clone().refuse(format!("`{range}` overlaps `{block}`, which members reach outside the cluster"));
                        other.iter().cloned().fold(refusal, Refusal::beside)
                    });
                    taken.chain(host_bits(range).map(|reason| at.clone().refuse(reason)))
                });
                at.faults([(&["servers"], even), (&["services"], shared)]).chain(absent).chain(ranged).collect()
            }
        }
    }
}
