use std::collections::{BTreeMap, BTreeSet};

use zirbana::filesystem::Server;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Kind};
use zirbana::values::View;
use zirbana::{environment::Environment, errors::grouped};
use zirbana_placement::inventory::{Availability, Evidence, Limits};
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::scheduling::{Schedule, SearchLimits};
use zirbana_placement::selection::Change;
use zirbana_placement::services::{Hosting, Instance, NativeNames};
use zirbana_placement::{PlanError, dependencies::Relation};
use zirbana_reachability::networks::{Attachment, Host, Interface, Network};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn observed(environment: &Environment) -> Evidence {
    let machines = environment.machines.iter().map(|machine| {
        let availability = if machine.is_permanent() { Availability::Active } else { Availability::Unordered };
        let limits = Limits { availability, cpus: Some(4), memory_bytes: Some(64 << 30), gpus: Some(1), disk_bytes: Some(80 << 30), ..Limits::default() };
        (machine.id.name().clone(), limits)
    });
    Evidence { machines: machines.collect(), hosts: hosts(environment), ..Evidence::default() }
}

fn hosts(environment: &Environment) -> Vec<Host<Address>> {
    let supplied = environment.shared_filesystems.iter().map(|filesystem| &filesystem.id).filter(|id| matches!(environment.filesystem_server(id), Some(Server::Supplier(_)))).map(Address::from);
    let interfaces = environment.networks.iter().flat_map(|declared| {
        let network = Network { name: declared.id.to_string(), declared_by: environment.id.to_string(), identity: None, prefixes: declared.blocks.iter().copied().collect(), peers: BTreeMap::new() };
        let supplied = supplied.clone();
        declared.subnets.iter().flat_map(move |subnet| {
            let network = network.clone();
            let routes = subnet.routes.iter().map(|route| (route.to, Address::from(&route.via))).collect::<BTreeMap<_, _>>();
            let machines = subnet.members().map(Address::from).zip(subnet.cidr.hosts().skip(6));
            machines.chain(supplied.clone().zip(subnet.cidr.hosts().skip(100))).map(move |(host, address)| {
                let attachment = Attachment { range: subnet.cidr, address: Some(address) };
                (host, [Interface { routes: routes.clone(), forwards: true, ..Interface::new(network.clone(), attachment) }])
            })
        })
    });
    let hosts = grouped::<_, _, Vec<_>>(interfaces).into_iter().map(|(id, interfaces)| {
        let addresses = interfaces.iter().filter_map(|interface| interface.attachment.address).collect();
        Host { id, addresses, egress: None, interfaces }
    });
    hosts.collect()
}

pub fn deployed(placement: &Placement, observed: Evidence) -> Evidence {
    let on_machines = placement.allocations().map(|held| (held.workload.clone(), [(ComputeTarget::from(held.machine.clone()), held.copies)]));
    let in_clusters = placement.places().flat_map(|(workload, on)| {
        let clusters = on.places().occupied().into_iter().filter(|(target, _)| target.try_as_cluster_ref().is_some());
        clusters.map(move |held| (workload.clone(), [held]))
    });
    let instances = &placement.resources.instances;
    let stored = instances
        .iter()
        .filter(|instance| !matches!(instance.category, ServiceKind::Resource(ResourceKind::Cache) | ServiceKind::ReverseProxy))
        .flat_map(|instance| instance.hosting.machines().map(|on| (instance.address(), [on.name().clone()])));
    let hosted = instances.iter().filter(|instance| matches!(instance.hosting, Hosting::Provider { .. })).map(Instance::address);
    let shares = instances.iter().flat_map(|instance| &instance.shares).flat_map(|share| share.kind.messages().map(|message| &message.name).chain([&share.owner])).cloned();
    let mut present = hosted.chain(shares).collect::<BTreeSet<_>>();
    let relays = placement.dependencies.links().iter().filter(|link| link.to.kind() == Kind::Daemon && link.relation == Relation::Configures && present.contains(&link.from));
    let relays = relays.map(|link| link.to.clone()).collect::<Vec<_>>();
    present.extend(relays);
    Evidence { running: grouped(on_machines.chain(in_clusters)), retained: grouped(stored), present, ..observed }
}

pub fn scheduled(document: &Document, environment: &Environment, change: Change, evidence: Evidence) -> Result<Schedule, PlanError> {
    let intent = Intent::named(View { document, environment: Some(environment) }, &NativeNames::default()).map_err(PlanError::Refused)?;
    Ok(intent.schedule(environment, change, evidence))
}

pub fn changed(document: &Document, environment: &Environment, change: Change, evidence: Evidence) -> Result<Placement, PlanError> {
    scheduled(document, environment, change, evidence)?.solve(SearchLimits::default())
}

pub fn solved(document: &Document, environment: &Environment, evidence: Evidence) -> Result<Placement, PlanError> { changed(document, environment, Change::default(), evidence) }
