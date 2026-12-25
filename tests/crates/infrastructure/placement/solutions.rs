use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use microlp::SolveOptions;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::Kind;
use zirbana_placement::PlanError;
use zirbana_placement::dependencies::Relation;
use zirbana_placement::placement::{Placement, placed};
use zirbana_placement::scheduling::{Evidence, Limits};
use zirbana_placement::selection::Change;
use zirbana_placement::services::{Hosting, Instance, NativeNames};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn observed(environment: &Environment) -> Evidence {
    let limits = Limits { available: true, cpus: Some(8), memory_bytes: Some(64 << 30), gpus: Some(1), disk_bytes: Some(80 << 30), ..Limits::default() };
    let attached = environment.networks.iter().flat_map(|network| &network.subnets);
    let addresses = attached.flat_map(|subnet| subnet.machines.iter().zip(subnet.cidr.hosts().skip(6)).map(|(machine, address)| (machine.name().clone(), [address])));
    Evidence {
        machines: environment.machines.iter().map(|machine| (machine.id.name().clone(), limits.clone())).collect(),
        addresses: grouped::<Name, [IpAddr; 1], BTreeSet<_>>(addresses),
        ..Evidence::default()
    }
}

#[must_use]
pub fn deployed(placement: &Placement, observed: Evidence) -> Evidence {
    let running = placement.allocations().map(|allocation| (allocation.workload.clone(), [(allocation.machine.name().clone(), allocation.copies)]));
    let instances = &placement.resources.instances;
    let stored = instances
        .iter()
        .filter(|instance| !matches!(instance.category, ServiceKind::Resource(ResourceKind::Cache) | ServiceKind::ReverseProxy))
        .filter_map(|instance| Some((instance.address(), instance.placed.machine()?.name().clone())));
    let hosted = instances.iter().filter(|instance| matches!(instance.placed.hosting, Hosting::Provider(_))).map(Instance::address);
    let shares = instances.iter().flat_map(|instance| &instance.shares).flat_map(|share| share.kind.messages().map(|message| &message.name).chain([&share.owner])).cloned();
    let present = hosted.chain(shares).collect::<BTreeSet<_>>();
    let relays = placement.dependencies.links().iter().filter(|link| link.to.kind() == Kind::Daemon && link.relation == Relation::Configures && present.contains(&link.from));
    let relays = relays.map(|link| link.to.clone()).collect::<Vec<_>>();
    Evidence { running: grouped::<_, _, BTreeMap<_, _>>(running), retained: stored.collect(), present: present.into_iter().chain(relays).collect(), ..observed }
}

pub fn changed(document: &Document, environment: &Environment, change: Change, evidence: Evidence) -> Result<Placement, PlanError> {
    let candidates = placed(document, environment, &NativeNames::default()).map_err(PlanError::Refused)?;
    candidates.schedule(document, environment, change, evidence).solve(SolveOptions::default())
}

pub fn solved(document: &Document, environment: &Environment, evidence: Evidence) -> Result<Placement, PlanError> { changed(document, environment, Change::default(), evidence) }
