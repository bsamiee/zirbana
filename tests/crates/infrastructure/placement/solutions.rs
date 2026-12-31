use std::collections::{BTreeMap, BTreeSet};

use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::project::Document;
use zirbana::reference::{Address, Kind};
use zirbana::values::View;
use zirbana::{environment::Environment, errors::grouped};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::inventory::{Availability, Evidence, Limits, Workload};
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
        (machine.id.clone(), limits)
    });
    Evidence { machines: machines.collect(), hosts: hosts(environment), ..Evidence::default() }
}

fn hosts(environment: &Environment) -> Vec<Host<Address>> {
    let supplied = environment.shared_filesystems.iter().filter(|filesystem| filesystem.source.provider_scope().is_some()).map(|filesystem| Address::from(&filesystem.id));
    let interfaces = environment.networks.iter().flat_map(|declared| {
        let network = Network { name: declared.id.to_string(), declared_by: environment.id.to_string(), prefixes: declared.blocks.iter().copied().collect(), .. };
        let supplied = supplied.clone();
        declared.subnets.iter().flat_map(move |subnet| {
            let network = network.clone();
            let routes = subnet.routes.iter().map(|route| (route.to, Address::from(&route.via))).collect::<BTreeMap<_, _>>();
            let machines = environment.members(declared, Some(subnet.cidr)).map(|machine| Address::from(&machine.id)).collect::<BTreeSet<_>>();
            let machines = machines.into_iter().zip(subnet.cidr.hosts().skip(6));
            machines.chain(supplied.clone().zip(subnet.cidr.hosts().skip(100))).map(move |(host, address)| {
                let attachment = Attachment { range: subnet.cidr, address: Some(address) };
                (host, [Interface { routes: routes.clone(), forwards: true, ..Interface::new(network.clone(), attachment) }])
            })
        })
    });
    let hosts = grouped::<_, _, Vec<_>>(interfaces).into_iter().map(|(id, interfaces)| {
        let addresses = interfaces.iter().filter_map(|interface| interface.attachment.address).collect();
        Host { id, addresses, interfaces, .. }
    });
    hosts.collect()
}

pub fn deployed(placement: &Placement, observed: Evidence) -> Evidence {
    let on_machines = placement.allocations.iter().map(|held| (held.workload.clone(), Assignment::from_iter([(held.machine.clone(), held.copies)])));
    let in_clusters = placement.places().map(|(workload, on)| (workload, on.0.into_iter().filter(|(target, copies)| *copies > 0 && target.try_as_cluster_ref().is_some()).collect::<Assignment>()));
    let instances = &placement.resources.instances;
    let stored = instances.iter().filter(|instance| !matches!(instance.category, ServiceKind::Resource(ResourceKind::Cache) | ServiceKind::ReverseProxy));
    let stored = stored.map(|instance| (instance.address(), Workload { stored: instance.hosting.machines().cloned().collect(), .. }));
    let hosted = instances.iter().filter(|instance| matches!(instance.hosting, Hosting::Provider { .. })).map(Instance::address);
    let shares = instances.iter().flat_map(|instance| &instance.shares).flat_map(|share| share.kind.messages().map(|message| &message.name).chain([&share.owner])).cloned();
    let mut present = hosted.chain(shares).collect::<BTreeSet<_>>();
    let relays = placement.dependencies.links().iter().filter(|link| link.to.kind() == Kind::Daemon && link.relation == Relation::Configures && present.contains(&link.from));
    let relays = relays.map(|link| link.to.clone()).collect::<Vec<_>>();
    present.extend(relays);
    let running = on_machines.chain(in_clusters.filter(|(_, on)| !on.0.is_empty())).chain(present.into_iter().map(|address| (address, Assignment::default())));
    let earlier = observed.workloads.into_iter().map(|(workload, known)| (workload, Workload { running: None, stored: BTreeSet::new(), ..known }));
    let workloads = earlier.chain(running.map(|(workload, on)| (workload, Workload { running: Some(on), .. }))).chain(stored).collect::<Evidence>().workloads;
    Evidence { workloads, ..observed }
}

pub fn scheduled(document: &Document, environment: &Environment, change: Change, evidence: Evidence) -> Result<Schedule, PlanError> {
    let view = View::new(document, environment);
    Ok(Intent::named(&view, &NativeNames::default()).map_err(PlanError::Refused)?.schedule(&view, change, evidence))
}

pub fn changed(document: &Document, environment: &Environment, change: Change, evidence: Evidence) -> Result<Placement, PlanError> {
    scheduled(document, environment, change, evidence)?.solve(SearchLimits::default())
}

pub fn solved(document: &Document, environment: &Environment, evidence: Evidence) -> Result<Placement, PlanError> { changed(document, environment, Change::default(), evidence) }
