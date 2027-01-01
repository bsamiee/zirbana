use std::collections::BTreeSet;

use itertools::Itertools;

use crate::builds::{Builder, Buildkit, Builds};
use crate::declaration::Identifies;
use crate::errors::{Refusal, Site, circular, listed, prefixed, repeated};
use crate::machine::{Capacity, Connection, HostIdentity, Machine, MachinePool, MachineReference, Retirement};
use crate::provider::azure;
use crate::reference::Address;
use crate::view::View;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(view: &View<'_>) -> Vec<Refusal> {
    let (site, environment) = (view.site(), view.environment);
    let reserved = view.reserved_ports().collect::<BTreeSet<_>>();
    let shared = repeated(reserved, |(machine, port)| format!("public routes enter `{machine}` on TCP port {port}. Use another port for SSH"));
    let jumps = view.rows::<Machine>().filter_map(|(at, machine)| Some((Address::from(&machine.id), Address::from(machine.connection.jump.as_ref()?), Some(at.keys(&["connection", "jump"])))));
    let retired = site.rows("retireMachines", &environment.retire_machines).filter_map(|(at, retirement)| retirement.check(&at, view));
    let twice = listed(&site.key("retireMachines"), environment.retire_machines.iter().map(|retirement| &retirement.machine));
    let builders = environment.builds.check(&site.key("builds"), view);
    circular(&jumps.collect_vec(), "is reached through").into_iter().chain(shared).chain(retired).chain(twice).chain(builders).collect()
}

impl<'document> View<'document> {
    pub(super) fn server(&self, id: &(impl Identifies<Machine> + ?Sized)) -> Result<&'document Machine, String> {
        let machine = self.usable::<Machine>(id)?;
        machine.unserved().map_or(Ok(machine), Err)
    }

    pub(super) fn lacks(&self, reference: &MachineReference) -> Option<String> {
        match reference {
            MachineReference::Machine(id) => self.usable::<Machine>(id).err().map(|reason| format!("{reason}{}", prefixed(". ", self.find::<Machine>(id).map(|_| "State the pool in its place")))),
            MachineReference::Pool(id) => self.usable(id).err(),
        }
    }
}

// --- [MACHINES]

impl Machine {
    pub(crate) fn check(&self, at: &Site, view: &View<'_>) -> Vec<Refusal> {
        let Self { capacity, connection: Connection { user, port, private, jump, .. }, upkeep, boot, origin, .. } = self;
        let (id, offering, launch) = (self.declaration(), capacity.offering(), self.launch());
        let (is_direct, exists) = (offering.is_none(), origin.id().is_some());
        let is_joined = view.environment.subnets_for(self).next().is_some();
        let is_sourced = view.environment.ssh_sources(self).next().is_some();
        let is_reserved = view.environment.addresses.iter().any(|address| address.on == self.id && !address.detached);
        let unfit = launch.and_then(|launch| match user {
            None => launch.needs_login.then(|| "needs the login its image supplies, such as `ubuntu`".to_owned()),
            Some(user) if !user.is_portable() => Some("needs a login that `useradd` of every distribution creates: up to 32 ASCII letters, digits, `.`, `_` and `-`, with no `-` first".to_owned()),
            Some(user) if user.is_service_account() => Some(format!("takes no login as `{user}`, an account that images have for a service. State a name of your own, such as `deploy`")),
            Some(_) => None,
        });
        let withheld = launch.and_then(|launch| launch.withheld).filter(|_| *private == Some(false) && !is_reserved);
        let is_exposed = self.reach().login().is_some_and(|login| login.private != Some(true) || !is_joined);
        at.faults([
            (&["capacity"], (is_direct && exists).then(|| format!("`{id}` is reached over SSH, where no provider issues a native ID. Drop `existing` or `adopt`"))),
            (
                &["capacity"],
                (exists && offering.is_some_and(|offering| offering.launch.is_some())).then(|| format!("`{id}` names a server that exists. Drop its `launch` or `order`, or its native ID")),
            ),
            (
                &["connection"],
                (is_direct && (user.is_some() || port.is_some() || private.is_some()))
                    .then(|| format!("`{id}` is reached over SSH. State its `user` and `port` in `ssh`, and drop `private`, which is for a provider's server")),
            ),
            (&["connection", "user"], unfit.map(|reason| format!("`{id}` {reason}"))),
            (&["connection", "private"], withheld.map(|field| format!("`{id}` launches without a public address to reach. State `{field}` as `true` in its `launch`, or reserve an address for it"))),
            (&["connection", "jump"], jump.as_ref().and_then(|jump| view.usable::<Self>(jump).map_or_else(Some, |through| through.unserved().filter(|_| self.unserved().is_none())))),
            (&["boot"], boot.as_ref().filter(|_| launch.is_none()).map(|_| format!("`{id}` is not ordered here, so it keeps the boot disk it has. Drop `boot`, or state what to launch"))),
            (&["upkeep", "firewall"], (upkeep.firewall && is_exposed && !is_sourced).then(|| format!("`{id}` needs SSH source ranges in `operators` of its network or environment"))),
        ])
        .collect()
    }
}

impl MachinePool {
    pub(crate) fn check(&self, at: &Site, _: &View<'_>) -> impl Iterator<Item = Refusal> + use<> {
        let Self { id, capacity, max, min, connection, .. } = self;
        let launch = capacity.offering().and_then(|offering| offering.launch);
        let is_wired = matches!(capacity, Capacity::Azure(azure::VirtualMachine { launch: Some(azure::Launch { network_interface: Some(_), .. }), .. }));
        let is_pinned = matches!(connection.host, Some(HostIdentity::Key(_)));
        at.faults([
            (&["id"], Self::member(id.name(), max.get()).err().map(|_| format!("`{id}` is too long a name to give its member {max} one of its own"))),
            (&["capacity"], launch.is_none().then(|| format!("`{id}` orders its members. State the `launch` or `order` of its capacity"))),
            (
                &["capacity", "azure.virtualMachine", "launch", "networkInterface"],
                (is_wired && max.get() > 1).then(|| format!("one network interface serves one member. Let a subnet list `{id}` in its place")),
            ),
            (&["min"], (*min > max.get()).then(|| format!("{min} members are more than the {max} of `max`"))),
            (&["connection", "host"], is_pinned.then(|| "each member has a host key of its own. Leave this one out, or state the `hostAuthority` that signs them".to_owned())),
        ])
    }
}

impl Retirement {
    fn check(&self, at: &Site, view: &View<'_>) -> Option<Refusal> {
        let (machine, declared) = (&self.machine, view.find(&self.machine)?);
        let reason = declared.pool.as_ref().map_or_else(|| format!("`{machine}` is still declared. Remove it from `machines` to retire it"), |pool| format!("`{pool}` retires `{machine}` by itself"));
        Some(at.key("machine").refuse(reason).beside(Site::from(declared.declaration())))
    }
}

// --- [BUILDERS]

impl Builds {
    pub(super) fn check(&self, at: &Site, view: &View<'_>) -> Vec<Refusal> {
        let builders = at.rows("builders", self.builders.iter().flatten());
        let encrypted = builders.clone().filter_map(|(at, builder)| match builder {
            Builder::Buildkit(Buildkit { endpoint, tls: Some(_) }) if endpoint.as_ref().scheme() == "unix" =>
                Some(at.keys(&["buildkit", "tls"]).refuse(format!("`{endpoint}` is a socket of this computer, which takes no TLS"))),
            Builder::Local | Builder::Machine(_) | Builder::Buildkit(_) => None,
        });
        let machines = builders.filter_map(|(at, builder)| Some((at.key("machine"), builder.try_as_machine_ref()?)));
        let unserved = machines.clone().filter_map(|(at, reference)| {
            let reason = match reference {
                _ if view.environment.is_local() => Some(format!("`{reference}` belongs to one environment. State this builder in the `builds` of that environment")),
                MachineReference::Machine(machine) => view.lacks(reference).or_else(|| view.server(machine).err()),
                MachineReference::Pool(_) => view.lacks(reference),
            };
            Some(at.refuse(reason?))
        });
        let twice = repeated(machines.map(|(at, reference)| (reference, at)), |reference| format!("`{reference}` is a builder already"));
        encrypted.chain(unserved).chain(twice).collect()
    }
}
