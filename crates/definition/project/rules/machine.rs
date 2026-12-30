use std::collections::BTreeSet;

use itertools::Itertools;

use crate::errors::{Refusal, Site, circular, listed, repeated};
use crate::machine::{Capacity, Machine, MachineReference, Retirement};
use crate::provider::digitalocean;
use crate::reference::Address;
use crate::rules::Scope;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { environment, site, routes, .. } = scope;
    let pools = site.rows("machinePools", &environment.machine_pools).flat_map(|(at, pool)| pool.check(&at));
    let machines = environment.machine_sites().flat_map(|(at, machine)| machine.check(&at).chain(check_machine(scope, &at, machine)));
    let reserved = environment.reserved_ports(routes.iter().map(|(_, route)| route)).collect::<BTreeSet<_>>();
    let shared = repeated(reserved, |(machine, port)| format!("public routes enter `{machine}` on TCP port {port}. Use another port for SSH"));
    pools.chain(machines).chain(check_jumps(scope)).chain(shared).chain(check_retirements(scope)).chain(check_builders(scope)).collect()
}

fn check_machine(Scope { environment, .. }: &Scope<'_>, at: &Site, machine: &Machine) -> impl Iterator<Item = Refusal> + use<> {
    let Machine { capacity, upkeep, .. } = machine;
    let (id, launch) = (machine.declaration(), machine.launch());
    let networks = environment.subnets_for(&machine.id).map(|(network, _)| network).collect_vec();
    let is_attached = networks.iter().any(|network| network.provider.as_ref().is_some_and(|provider| provider.hosts(capacity)));
    let loose = launch.filter(|offering| offering.unattached && !is_attached);
    let loose = loose.map(|_| format!("`{id}` has no network to launch in. State one in `launch`, or list `{id}` in a subnet of a network at its provider"));
    let is_unpaired = matches!(capacity, Capacity::Digitalocean(digitalocean::Droplet { launch: Some(digitalocean::Launch { subnet: Some(_), vpc: None, .. }), .. }));
    let unpaired = (is_unpaired && launch.is_some() && !is_attached).then(|| format!("`{id}` states a subnet without the VPC that holds it. State `vpc` beside it"));
    let sources = networks.iter().copied().map(Some).chain(networks.is_empty().then_some(None)).any(|network| !environment.operator_ranges(network).is_empty());
    let is_exposed = machine.reach().login().is_some_and(|login| login.private != Some(true) || networks.is_empty());
    let unguarded = (upkeep.firewall && is_exposed && !sources).then(|| format!("`{id}` needs SSH source ranges in `operators` of its network or environment"));
    at.faults([(&["capacity"], loose), (&["capacity", "digitalocean.droplet", "launch", "subnet"], unpaired), (&["upkeep", "firewall"], unguarded)])
}

fn check_jumps(scope: &Scope<'_>) -> Vec<Refusal> {
    let jumps = scope.environment.machines.iter().filter_map(|machine| Some((&machine.id, machine.connection.jump.as_ref()?, Site::from(machine.declaration()).keys(&["connection", "jump"]))));
    let absent = jumps.clone().filter_map(|(_, jump, at)| Some(at.refuse(scope.absent(jump)?)));
    let references = jumps.map(|(id, jump, at)| (Address::from(id), Address::from(jump), Some(at))).collect::<Vec<_>>();
    absent.chain(circular(&references, "is reached through")).collect()
}

fn check_retirements(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { environment, site, .. } = scope;
    let refused = site.rows("retireMachines", &environment.retire_machines).filter_map(|(at, retirement @ Retirement { machine, .. })| {
        let (declared, reason) = match scope.machine(machine) {
            Some(Machine { pool: Some(pool), .. }) => (Address::from(pool), format!("`{pool}` retires `{machine}` by itself")),
            Some(_) => (machine.into(), format!("`{machine}` is still declared. Remove it from `machines` to retire it")),
            None => return retirement.check(&at),
        };
        Some(at.key("machine").refuse(reason).beside(Site::from(declared)))
    });
    refused.chain(listed(&site.key("retireMachines"), environment.retire_machines.iter().map(|retirement| &retirement.machine))).collect()
}

fn check_builders(scope: &Scope<'_>) -> Vec<Refusal> {
    let (builds, at) = (&scope.environment.builds, scope.site.key("builds"));
    let unserved = builds.machines(&at).filter_map(|(at, reference)| {
        let reason = match reference {
            MachineReference::Machine(machine) => scope.undeployable(machine),
            MachineReference::Pool(pool) => scope.absent(pool),
        };
        Some(at.refuse(reason?))
    });
    builds.check(&at).into_iter().chain(unserved).collect()
}
