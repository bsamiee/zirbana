use core::net::IpAddr;
use std::collections::BTreeSet;

use itertools::Itertools;
use tokio::net::lookup_host;
use url::Url;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::machine::{Machine, Reach};
use zirbana::provider::Store;
use zirbana::reference::{Address, Id, Kind};
use zirbana_k3s::membership::Quorum;
use zirbana_placement::catalog::interface;
use zirbana_placement::placement::Placement;
use zirbana_reachability::networks::Topology;

use crate::notes::Note;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn shared_losses(named: &Environment, placement: &Placement) -> Vec<Note> {
    let copies = placement.allocations.iter().filter(|held| matches!(held.workload.kind(), Kind::Process | Kind::Instance)).map(|held| (held.workload.clone(), [&held.machine]));
    let copies = grouped::<_, _, BTreeSet<_>>(copies);
    let quorums = named.clusters.iter().filter_map(|cluster| Some((Address::from(&cluster.id), cluster.k3s()?.servers.iter().collect::<BTreeSet<_>>()))).collect_vec();
    let spread = copies.iter().chain(quorums.iter().map(|(cluster, servers)| (cluster, servers))).filter(|(_, machines)| machines.len() > 1);
    let unknown =
        |machines: &BTreeSet<&Id<{ Kind::Machine }>>| machines.iter().filter(|machine| placement.failure_domain(machine.name()).is_none()).map(|machine| Address::from(*machine)).collect_vec();
    let doubted = spread.map(|(workload, machines)| (workload.clone(), unknown(machines))).filter(|(_, machines)| !machines.is_empty()).collect_vec();
    let doubt = (!doubted.is_empty())
        .then(|| Note::UnknownSites { machines: doubted.iter().flat_map(|(_, machines)| machines).cloned().collect(), workloads: doubted.iter().map(|(workload, _)| workload.clone()).collect() });
    let lost = quorums.iter().filter(|(_, servers)| servers.len() > 1).flat_map(|(cluster, servers)| {
        let quorum = Quorum { voters: servers.len() };
        let fatal = quorum.fatal(servers.iter().filter_map(|server| Some((placement.failure_domain(server.name())?, *server))));
        fatal.into_iter().map(move |(domain, servers)| Note::SharedQuorum { cluster: cluster.clone(), domain: domain.to_string(), servers: servers.len(), of: quorum.voters })
    });
    doubt.into_iter().chain(lost).collect()
}

pub(super) async fn shared_archives(named: &Environment, placement: &Placement, hosts: &Topology<Address>) -> Option<Note> {
    let Store::Compatible(store) = &named.backup.as_ref()?.store else { return None };
    let endpoint: &Url = store.endpoint.as_ref();
    let host = endpoint.host()?;
    let addresses = match host {
        url::Host::Ipv4(address) => vec![IpAddr::from(address)],
        url::Host::Ipv6(address) => vec![IpAddr::from(address)],
        url::Host::Domain(name) => lookup_host((name, 0)).await.map_or_default(|found| found.map(|address| address.ip().to_canonical()).collect()),
    };
    let has_address = |machine: &Machine| {
        let reported = hosts.host(&(&machine.id).into()).into_iter().flat_map(|host| &host.interfaces);
        reported.filter_map(|interface| interface.attachment.address).any(|address| addresses.contains(&address))
    };
    let is_dialed = |machine: &Machine| matches!(machine.reach(), Reach::Direct(dialed, _) if dialed.to_string() == host.to_string());
    let machine = named.machines.iter().find(|machine| is_dialed(machine) || has_address(machine))?;
    let domain = placement.failure_domain(machine.id.name());
    let is_lost = |on: &Id<{ Kind::Machine }>| *on == machine.id || domain.is_some() && placement.failure_domain(on.name()) == domain;
    let holding = placement.resources.instances.iter().filter(|instance| interface(instance.category).keeps_data).map(|instance| (instance.address(), instance.hosting.machines().collect_vec()));
    let mounted = placement.resources.volumes.iter().map(|volume| (Address::from(&volume.id), volume.on.machines().collect_vec()));
    let data = holding.chain(mounted).filter(|(_, machines)| !machines.is_empty() && machines.iter().all(|on| is_lost(on))).map(|(data, _)| data).collect::<BTreeSet<_>>();
    (!data.is_empty()).then(|| Note::SharedArchives { machine: Address::from(&machine.id), domain: domain.map_or_else(|| machine.id.to_string(), ToString::to_string), data })
}
