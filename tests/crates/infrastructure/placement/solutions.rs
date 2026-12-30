use std::collections::{BTreeMap, BTreeSet};

use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::project::Document;
use zirbana::reference::{Address, Kind};
use zirbana::{environment::Environment, errors::grouped};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::inventory::{Availability, Evidence, Limits};
use zirbana_placement::placement::{Placement, placed};
use zirbana_placement::scheduling::SearchLimits;
use zirbana_placement::selection::Change;
use zirbana_placement::services::{Hosting, Instance, NativeNames};
use zirbana_placement::{PlanError, dependencies::Relation};
use zirbana_reachability::networks::{Attachment, Host, Interface, Network, NextHop};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn observed(environment: &Environment) -> Evidence {
    let limits = Limits { availability: Availability::Active, cpus: Some(8), memory_bytes: Some(64 << 30), gpus: Some(1), disk_bytes: Some(80 << 30), ..Limits::default() };
    Evidence { machines: environment.machines.iter().map(|machine| (machine.id.name().clone(), limits.clone())).collect(), hosts: hosts(environment), ..Evidence::default() }
}

fn hosts(environment: &Environment) -> Vec<Host<Address>> {
    let interfaces = environment.networks.iter().flat_map(|declared| {
        let network = Network { name: declared.id.to_string(), declared_by: environment.id.to_string(), identity: None, prefixes: declared.blocks.iter().copied().collect(), peers: BTreeMap::new() };
        declared.subnets.iter().flat_map(move |subnet| {
            let network = network.clone();
            let routes = subnet.routes.iter().map(|route| (route.to, NextHop::Host(Address::from(&route.via)))).collect::<BTreeMap<_, _>>();
            subnet.members().zip(subnet.cidr.hosts().skip(6)).map(move |(machine, address)| {
                let attachment = Attachment { range: subnet.cidr, address: Some(address) };
                (machine, [Interface { device: None, network: network.clone(), attachment, masquerade: None, routes: routes.clone(), forwards: true }])
            })
        })
    });
    let hosts = grouped::<_, _, Vec<_>>(interfaces).into_iter().map(|(machine, interfaces)| {
        let addresses = interfaces.iter().filter_map(|interface| interface.attachment.address).collect();
        Host { id: machine.into(), addresses, egress: None, interfaces }
    });
    hosts.collect()
}

#[must_use]
pub fn deployed(placement: &Placement, observed: Evidence) -> Evidence {
    let running = placement.allocations().map(|allocation| (allocation.workload.clone(), [(allocation.machine.name().clone(), allocation.copies)]));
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
    let clustered =
        placement.processes.iter().filter_map(|run| if let Assignment::Cluster { cluster, copies } = &run.on { Some((Address::from(&run.process), (cluster.clone(), *copies))) } else { None });
    Evidence { running: grouped(running), clustered: clustered.collect(), retained: grouped(stored), present, ..observed }
}

pub fn changed(document: &Document, environment: &Environment, change: Change, evidence: Evidence) -> Result<Placement, PlanError> {
    let candidates = placed(document, environment, &NativeNames::default()).map_err(PlanError::Refused)?;
    candidates.schedule(environment, change, evidence).solve(SearchLimits::default())
}

pub fn solved(document: &Document, environment: &Environment, evidence: Evidence) -> Result<Placement, PlanError> { changed(document, environment, Change::default(), evidence) }
