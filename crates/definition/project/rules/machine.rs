use std::collections::BTreeSet;

use itertools::Itertools;

use crate::builds::{Builder, Buildkit, Builds};
use crate::declaration::Identifies;
use crate::environment::Environment;
use crate::errors::{Refusal, Site, circular, listed, repeated};
use crate::machine::{Capacity, Connection, Machine, MachineReference, Retirement, Ssh, StorageDisposition};
use crate::provider::{Login, digitalocean};
use crate::reference::Address;
use crate::values::View;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(view: View<'_>, environment: &Environment) -> Vec<Refusal> {
    let site = view.site();
    let (routes, _) = view.addressed_routes();
    let reserved = environment.reserved_ports(routes.iter().map(|(_, route)| route)).collect::<BTreeSet<_>>();
    let shared = repeated(reserved, |(machine, port)| format!("public routes enter `{machine}` on TCP port {port}. Use another port for SSH"));
    let jumps = view.rows::<Machine>().filter_map(|(at, machine)| Some((Address::from(&machine.id), Address::from(machine.connection.jump.as_ref()?), Some(at.keys(&["connection", "jump"])))));
    let retired = site.rows("retireMachines", &environment.retire_machines).filter_map(|(at, retirement)| retirement.check(&at, view));
    let twice = listed(&site.key("retireMachines"), environment.retire_machines.iter().map(|retirement| &retirement.machine));
    circular(&jumps.collect_vec(), "is reached through").into_iter().chain(shared).chain(retired).chain(twice).collect()
}

impl<'document> View<'document> {
    pub(super) fn server(self, id: &(impl Identifies<Machine> + ?Sized)) -> Result<&'document Machine, String> {
        let machine = self.usable::<Machine>(id)?;
        machine.unserved().map_or(Ok(machine), Err)
    }

    pub(super) fn lacks(self, reference: &MachineReference) -> Option<String> {
        match reference {
            MachineReference::Machine(id) => self.usable(id).err(),
            MachineReference::Pool(id) => self.usable(id).err(),
        }
    }
}

// --- [MACHINES]

impl Machine {
    pub(crate) fn check(&self, at: &Site, view: View<'_>) -> Vec<Refusal> {
        let Some(environment) = view.environment else { return Vec::new() };
        let Self { capacity, connection: Connection { user, port, private, jump, .. }, upkeep, boot, origin, .. } = self;
        let (id, launch) = (self.declaration(), self.launch());
        let (is_direct, exists) = (matches!(capacity, Capacity::Ssh(_)), origin.id().is_some());
        let issued = (is_direct && exists).then(|| format!("`{id}` is reached over SSH, where no provider issues a native ID. Drop `existing` or `adopt`"));
        let relaunched = capacity.offering().filter(|offering| offering.launches && exists);
        let relaunched = relaunched.map(|_| format!("`{id}` names a server that exists. Drop its `launch` or `order`, or its native ID"));
        let lacking = launch.and_then(|offering| offering.lacks).map(|lacks| format!("`{id}` needs {lacks} to launch in"));
        let doubled = (is_direct && (user.is_some() || port.is_some() || private.is_some()))
            .then(|| format!("`{id}` is reached over SSH. State its `user` and `port` in `ssh`, and drop `private`, which is for a provider's server"));
        let unnamed = launch.and_then(|offering| offering.login.refused(user.as_ref())).map(|reason| format!("`{id}` {reason}"));
        let is_closed = launch.is_some_and(|offering| offering.login == Login::Root) && port.is_some_and(|port| port != Ssh::default_port());
        let closed = is_closed.then(|| format!("`{id}` launches with SSH on port {} alone. Another port needs a post-install script in the order that sets it", Ssh::default_port()));
        let boot = boot.as_ref().and_then(|boot| match capacity {
            Capacity::Aws(_) | Capacity::Azure(_) | Capacity::Google(_) | Capacity::Incus(_) if launch.is_none() => Some("state a launch image to size a new boot disk"),
            Capacity::Incus(_) if boot.kind.is_some() => Some("the Incus storage pool fixes the boot disk type"),
            Capacity::Azure(_) if boot.kind.as_ref().is_some_and(|kind| kind.iops.is_some() || kind.throughput.is_some()) => Some("Azure fixes the IOPS and throughput of a boot disk from its type"),
            Capacity::Aws(_) | Capacity::Azure(_) | Capacity::Google(_) | Capacity::Incus(_) => None,
            Capacity::Digitalocean(_) | Capacity::Hostinger(_) => Some("the provider fixes the boot disk from the machine size"),
            Capacity::Ssh(_) => Some("an SSH machine already has a boot disk"),
        });

        let networks = environment.subnets_for(&self.id).map(|(network, _)| network).collect_vec();
        let is_attached = networks.iter().any(|network| network.provider.as_ref().is_some_and(|provider| provider.hosts(capacity)));
        let loose = launch.filter(|offering| offering.unattached && !is_attached);
        let loose = loose.map(|_| format!("`{id}` has no network to launch in. State one in `launch`, or list `{id}` in a subnet of a network at its provider"));
        let is_unpaired = matches!(capacity, Capacity::Digitalocean(digitalocean::Droplet { launch: Some(digitalocean::Launch { subnet: Some(_), vpc: None, .. }), .. }));
        let unpaired = (is_unpaired && launch.is_some() && !is_attached).then(|| format!("`{id}` states a subnet without the VPC that holds it. State `vpc` beside it"));
        let sources = networks.iter().copied().map(Some).chain(networks.is_empty().then_some(None)).any(|network| !environment.operator_ranges(network).is_empty());
        let is_exposed = self.reach().login().is_some_and(|login| login.private != Some(true) || networks.is_empty());
        let unguarded = (upkeep.firewall && is_exposed && !sources).then(|| format!("`{id}` needs SSH source ranges in `operators` of its network or environment"));
        at.faults([
            (&["capacity"], issued),
            (&["capacity"], relaunched),
            (&["capacity"], lacking),
            (&["capacity"], loose),
            (&["capacity", "digitalocean.droplet", "launch", "subnet"], unpaired),
            (&["connection"], doubled),
            (&["connection", "user"], unnamed),
            (&["connection", "port"], closed),
            (&["connection", "jump"], jump.as_ref().and_then(|jump| view.usable(jump).err())),
            (&["boot"], boot.map(|reason| format!("`{id}`: {reason}"))),
            (&["upkeep", "firewall"], unguarded),
        ])
        .collect()
    }
}

impl Retirement {
    fn check(&self, at: &Site, view: View<'_>) -> Option<Refusal> {
        let Self { machine, capacity, storage, .. } = self;
        if let Some(declared) = view.find(machine) {
            let reason =
                declared.pool.as_ref().map_or_else(|| format!("`{machine}` is still declared. Remove it from `machines` to retire it"), |pool| format!("`{pool}` retires `{machine}` by itself"));
            return Some(at.key("machine").refuse(reason).beside(Site::from(declared.declaration())));
        }
        let (field, reason) = match (capacity, storage) {
            (Capacity::Ssh(_), _) => ("capacity", "is reached over SSH, so no provider can retire it"),
            (Capacity::Digitalocean(_) | Capacity::Hostinger(_) | Capacity::Incus(_), StorageDisposition::Retain) => ("storage", "loses its root disk with the server. State `delete` to accept that"),
            (Capacity::Digitalocean(_) | Capacity::Hostinger(_) | Capacity::Incus(_), StorageDisposition::Delete) | (Capacity::Aws(_) | Capacity::Azure(_) | Capacity::Google(_), _) => return None,
        };
        Some(at.key(field).refuse(format!("`{machine}` {reason}")))
    }
}

// --- [BUILDERS]

impl Builds {
    pub(super) fn check(&self, at: &Site, view: View<'_>) -> Vec<Refusal> {
        let builders = at.rows("builders", self.builders.iter().flatten());
        let encrypted = builders.clone().filter_map(|(at, builder)| match builder {
            Builder::Buildkit(Buildkit { endpoint, tls: Some(_) }) if endpoint.is_socket() =>
                Some(at.keys(&["buildkit", "tls"]).refuse(format!("`{endpoint}` is a socket of this computer, which takes no TLS"))),
            Builder::Local | Builder::Machine(_) | Builder::Buildkit(_) => None,
        });
        let machines = builders.filter_map(|(at, builder)| if let Builder::Machine(reference) = builder { Some((at.key("machine"), reference)) } else { None });
        let unserved = machines.clone().filter_map(|(at, reference)| {
            let reason = match (view.environment, reference) {
                (None, _) => Some(format!("`{reference}` belongs to one environment. State this builder in the `builds` of that environment")),
                (Some(_), MachineReference::Machine(machine)) => view.server(machine).err(),
                (Some(_), MachineReference::Pool(_)) => view.lacks(reference),
            };
            Some(at.refuse(reason?))
        });
        let twice = repeated(machines.map(|(at, reference)| (reference, at)), |reference| format!("`{reference}` is a builder already"));
        encrypted.chain(unserved).chain(twice).collect()
    }
}
