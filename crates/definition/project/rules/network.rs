use core::mem::discriminant;

use ipnet::IpNet;
use itertools::Itertools;

use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject, grouped, repeated};
use crate::machine::{Machine, MachineReference};
use crate::network::{INTERNET, Mesh, Provider, Region, StaticRoute, Subnet, Vpc, Wireguard, host_bits, overlap, overlapping};
use crate::reference::{Id, Kind, Origin};
use crate::rules::Scope;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { environment, site, .. } = scope;
    let networks = site.rows("networks", &environment.networks);
    let subnets = networks.clone().flat_map(|(at, network)| at.rows("subnets", &network.subnets).map(move |(at, subnet)| (at, network, subnet)));
    let ranges = networks.clone().map(|(at, network)| {
        let ranges = at.rows("subnets", &network.subnets).map(|(at, subnet)| (at.key("cidr"), &subnet.cidr));
        let shared = match &network.provider {
            Some(Provider::Digitalocean(Region { credential, .. })) => (None, credential.as_ref()),
            None | Some(_) => (Some(at), None),
        };
        (shared, ranges)
    });
    let overlapped = grouped::<_, _, Vec<_>>(ranges).into_values().flat_map(overlapping);
    let members = subnets.clone().flat_map(|(at, network, subnet)| {
        let attached = attached(scope, &at, subnet).into_iter().unique_by(|(_, machine)| &machine.id);
        let attached = attached.filter(|(_, machine)| network.provider.as_ref().is_some_and(|provider| provider.hosts(&machine.capacity)));
        attached.map(|(at, machine)| (machine.declaration(), at)).collect_vec()
    });
    let shared = repeated(members, |declared| format!("`{declared}` is in another subnet already, and a provider's machine joins one"));
    let refused = networks.flat_map(|(at, network)| network.check(&at).into_iter().chain(check_access(scope, network, &at)));
    let within = subnets.flat_map(|(at, network, subnet)| check_members(scope, network, subnet, &at).into_iter().chain(check_routes(environment, network, subnet, &at)));
    let operators = site.rows("operators", &environment.operators).filter_map(|(at, range)| Some(at.refuse(host_bits(range)?)));
    refused.chain(within).chain(operators).chain(overlapped).chain(shared).chain(check_peerings(scope)).chain(check_mesh(scope)).collect()
}

fn check_access(Scope { environment, routes, .. }: &Scope<'_>, network: &Vpc, root: &Site) -> Vec<Refusal> {
    let Vpc { id, operators, provider, origin, .. } = network;
    let exposed = environment.public_ssh(network).collect_vec();
    let sources = environment.operator_ranges(Some(network));
    let manages_ingress = provider.is_some() && *origin == Origin::Create;
    let unopened = match (manages_ingress, operators.as_slice(), sources, exposed.as_slice()) {
        (false, [_, ..], ..) if !environment.members(network).any(|machine| machine.upkeep.firewall) =>
            Some("no managed firewall uses these ranges. Enable `upkeep.firewall` on an attached machine or omit `operators`".to_owned()),
        (true, _, [], [(machine, _), ..]) => Some(format!("`{}` takes SSH at a public address. State the source ranges that reach it, such as `203.0.113.0/24`", machine.id)),
        _ => None,
    };
    let is_narrowed = manages_ingress && !sources.is_empty() && IpNet::aggregate(&sources.to_vec()) != INTERNET;
    let public_ports = environment.ingress_ports(network, environment.public_ingress(routes.iter().map(|(_, route)| route)));
    let clashing = exposed.iter().filter(|(_, port)| is_narrowed && public_ports.clone().any(|open| open == port.get())).map(|(machine, port)| {
        let reason = format!("public routes open TCP port {port} on `{id}` to every IPv4 and IPv6 address, and its `operators` name fewer. Use another port for SSH");
        Site::from(machine.declaration()).keys(&["connection", "port"]).refuse(reason)
    });
    root.faults([(&["operators"], unopened)]).chain(clashing).collect()
}

// --- [SUBNETS]

fn check_members(scope: &Scope<'_>, network: &Vpc, subnet: &Subnet, root: &Site) -> Vec<Refusal> {
    let Subnet { cidr, machines, location, .. } = subnet;
    let members = attached(scope, root, subnet).into_iter().flat_map(|(at, machine)| {
        let (declared, capacity) = (machine.declaration(), &machine.capacity);
        let (apart, launched) = match &network.provider {
            None => (None, None),
            Some(supplier) if !supplier.hosts(capacity) => (Some(format!("`{declared}` is at another provider, account or region than `{}`", network.id)), None),
            Some(supplier) => {
                let zoned = location.as_ref().zip(capacity.provider_scope().and_then(|held| held.location.zone())).filter(|(place, zone)| !supplier.reaches(place, zone));
                (zoned.map(|(place, zone)| format!("`{declared}` is in `{zone}`, and the subnet in `{place}`")), capacity.launch_subnet())
            }
        };
        let duplicate = launched.map(|named| {
            let reason = format!("`{declared}` launches in subnet `{named}`, and `{}` lists it in `{cidr}`. State one of the two", network.id);
            at.clone().refuse(reason).beside(Site::from(declared.clone()).key("capacity"))
        });
        apart.map(|reason| at.refuse(reason)).into_iter().chain(duplicate)
    });
    let is_ordered = |reference: &MachineReference| matches!(reference, MachineReference::Machine(id) if scope.machine(id).is_some_and(|machine| !machine.is_permanent()));
    let absent = root.rows("machines", machines).filter(|(_, reference)| !is_ordered(reference)).filter_map(|(at, reference)| Some(at.refuse(scope.absent(reference)?)));
    absent.chain(members).collect()
}

fn attached<'document>(scope: &Scope<'document>, root: &Site, subnet: &Subnet) -> Vec<(Site, &'document Machine)> {
    let joined = |reference: &MachineReference| match reference {
        MachineReference::Machine(id) => scope.machine(id).filter(|machine| machine.is_permanent()),
        MachineReference::Pool(_) => scope.environment.machines.iter().find(|machine| reference.includes(machine)),
    };
    root.rows("machines", &subnet.machines).filter_map(|(at, reference)| Some((at, joined(reference)?))).collect()
}

fn check_routes(environment: &Environment, network: &Vpc, subnet: &Subnet, root: &Site) -> Vec<Refusal> {
    let Subnet { cidr, routes, ipv6, .. } = subnet;
    let rows = root.rows("routes", routes);
    let twice = repeated(rows.clone().map(|(at, route)| (route.to.trunc(), at)), |to| format!("`{to}` is routed already"));
    let taken = |to: IpNet| match &network.provider {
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
    let unreached = |via: &Id<{ Kind::Machine }>| match &network.provider {
        None | Some(Provider::Digitalocean(_)) => (!subnet.contains(via)).then(|| format!("`{via}` is not in `{cidr}`, the subnet it routes for")),
        Some(Provider::Aws(_) | Provider::Azure(_) | Provider::Google(_)) => {
            let is_beside = network.subnets.iter().any(|held| held.cidr != *cidr && held.contains(via));
            (!is_beside).then(|| format!("`{via}` is in no other subnet of `{}`. A next hop stands outside the subnet it routes for", network.id))
        }
    };
    rows.flat_map(|(at, StaticRoute { to, via })| at.faults([(&["to"], taken(to.trunc())), (&["to"], host_bits(to)), (&["via"], unreached(via))])).chain(twice).collect()
}

// --- [PEERINGS]

fn check_peerings(scope: &Scope<'_>) -> Vec<Refusal> {
    let networks = &scope.environment.networks;
    let peerings = scope.site.rows("networks", networks).flat_map(|(at, network)| at.rows("peers", &network.peers).map(move |(at, peer)| (at, network, peer)));
    let ends = peerings.clone().map(|(at, network, peer)| (((&network.id).min(peer), (&network.id).max(peer)), at));
    let twice = repeated(ends, |(network, peer)| format!("`{network}` and `{peer}` peer already. Declare a peering at one of them"));
    let refused = peerings.unique_by(|&(_, network, peer)| (&network.id, peer)).flat_map(|(at, network, peer)| {
        let reasons = match networks.iter().filter(|held| held.id == *peer).exactly_one() {
            _ if network.id == *peer => vec!["a network cannot peer with itself".to_owned()],
            Ok(remote) => peering_conflicts(network, remote),
            Err(_) => scope.absent(peer).into_iter().collect(),
        };
        reasons.into_iter().map(move |reason| at.clone().refuse(reason))
    });
    refused.chain(twice).collect()
}

fn peering_conflicts(network: &Vpc, remote: &Vpc) -> Vec<String> {
    let (near, far) = (&network.id, &remote.id);
    let apart = match (&network.provider, &remote.provider) {
        (Some(Provider::Digitalocean(own)), Some(Provider::Digitalocean(other))) =>
            (own.credential != other.credential).then(|| format!("DigitalOcean peers networks of one account, and `{near}` and `{far}` state different credentials")),
        (Some(own), Some(other)) => (discriminant(own) != discriminant(other)).then(|| format!("`{near}` and `{far}` are at different providers")),
        (None, _) | (_, None) => Some(format!("a peering needs a `provider` in `{near}` and in `{far}`")),
    };
    let shared = network.blocks.iter().cartesian_product(&remote.blocks).filter(|(own, other)| overlap(own, other));
    apart.into_iter().chain(shared.map(|(own, other)| format!("`{own}` overlaps `{other}` of `{far}`"))).collect()
}

// --- [MESH]

fn check_mesh(scope: &Scope<'_>) -> Vec<Refusal> {
    let Some(mesh) = scope.document.mesh(scope.environment) else { return Vec::new() };
    let at = scope.environment.mesh.as_ref().map_or_else(|| Site::from(Subject::Backend), |_| scope.site.clone()).key("mesh");
    let ranges = if let Mesh::Wireguard(network) = mesh { check_wireguard(scope, network, &at.key("wireguard.network")) } else { Vec::new() };
    mesh.check(&at).into_iter().chain(ranges).collect()
}

fn check_wireguard(scope: &Scope<'_>, Wireguard { range, relay, .. }: &Wireguard, root: &Site) -> Vec<Refusal> {
    let machines = &scope.environment.machines;
    let absent = relay.as_ref().and_then(|relay| scope.absent(relay));
    let unfit = range.and_then(|range| match range.hosts().count() {
        _ if range != range.trunc() => host_bits(&range.into()),
        _ if !range.network().is_private() || !range.broadcast().is_private() => Some(format!("`{range}` is no private range. Use one such as `10.77.0.0/24`")),
        hosts if hosts < machines.len() => Some(format!("`{range}` has {hosts} addresses, and `{}` has {} machines", scope.environment.id, machines.len())),
        _ => None,
    });
    let blocks = scope.site.rows("networks", &scope.environment.networks).flat_map(|(at, network)| at.rows("blocks", &network.blocks).map(move |(at, block)| (at, network, block)));
    let taken = range.iter().flat_map(|range| {
        let shared = blocks.clone().filter(move |(.., block)| overlap(block, &(*range).into()));
        shared.map(move |(at, network, block)| root.key("range").refuse(format!("`{range}` overlaps `{block}` of `{}`, which its machines reach without the mesh", network.id)).beside(at))
    });
    root.faults([(&["range"], unfit), (&["relay"], absent)]).chain(taken).collect()
}
