use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::reference::{Id, Kind};
use zirbana_accounts::{Identity, Progress};
use zirbana_compute::machines::NetworkAttachment;
use zirbana_machine::Machine;
use zirbana_machine::sysctl::{self, forwarding_key};
use zirbana_state::environment::Snapshot;
use zirbana_state::journal::{Operation, OperationAction, OperationOutcome, OperationTarget};
use zirbana_virtual_networks::topology;

use super::group::{Goal, Group};
use super::{Topology, refuse};
use crate::DeploymentError;
use crate::provisioning::{Provisioning, Resource, Steps, allocation, recorded, submission};
use crate::record::Deployed;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Kernel {
    machine: String,
    keys: BTreeSet<String>,
}

impl Resource for Kernel {
    fn identity(&self) -> Identity { Identity { id: String::new(), immutable: String::new() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [GUESTS]

pub(super) async fn reconcile_guests(
    topology: &Topology<'_>,
    connections: &BTreeMap<Name, zirbana_ssh::Client>,
    attachments: &BTreeMap<Name, NetworkAttachment>,
    run: &mut Provisioning<'_, '_>,
) -> Result<(), DeploymentError> {
    for network in topology.environment.networks.iter().filter(|network| network.provider.is_some()) {
        for (id, keys) in forwarded(network) {
            let name = id.name();
            if attachments.get(name).is_some_and(|attachment| attachment.ip_forwarding) {
                let connection = connections.get(name).ok_or_else(|| refuse(name, "the gateway cannot be reached to configure its guest kernel"))?;
                forward_guest(topology, (network, &id, keys), connection, run).await?;
            }
        }
    }
    Ok(())
}

pub(super) async fn repair_guest(topology: &Topology<'_>, ssh: &zirbana_ssh::Client, run: &mut Provisioning<'_, '_>, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
    let mut networks = topology.environment.networks.iter().filter(|network| network.provider.is_some());
    let Some((network, keys)) = networks.find_map(|network| Some((network, forwarded(network).remove(machine)?))) else { return Ok(false) };
    forward_guest(topology, (network, machine, keys), ssh, run).await
}

async fn forward_guest(
    topology: &Topology<'_>,
    (network, id, keys): (&Vpc, &Id<{ Kind::Machine }>, BTreeSet<&str>),
    ssh: &zirbana_ssh::Client,
    run: &mut Provisioning<'_, '_>,
) -> Result<bool, DeploymentError> {
    let (host, target) = (Machine::from(ssh.clone()), OperationTarget::GuestForwarding(id.clone()));
    let settings = keys.iter().map(|&key| (key, "1".to_owned())).collect::<BTreeMap<_, _>>();
    let machine = native(run.state(), id.name())?;
    let desired = Kernel { machine, keys: keys.into_iter().map(str::to_owned).collect() };
    let read = async || Ok::<_, DeploymentError>(sysctl::matches(&host, &settings).await?.then(|| desired.clone()));
    let pending = run.state().journal().unsettled_for(&target, OperationAction::Attach).is_some();
    if !pending && recorded::<Kernel>(run.state(), &target)?.as_ref() == Some(&desired) && read().await?.is_some() {
        return Ok(true);
    }
    let steps = Steps::of(
        async |_| read().await,
        |found, _| found.is_some(),
        async |_, _| {
            sysctl::reconcile(&host, &topology.owner(network.id.name()).simple().to_string(), &settings).await?;
            Ok(submission(None, None))
        },
        async |_| Ok(Progress::Finished),
    );
    Ok(run.converge(&run.operation(&target, OperationAction::Attach), Steps { machine: Some(id.clone()), ..steps }).await?.is_ready())
}

fn forwarded(network: &Vpc) -> BTreeMap<Id<{ Kind::Machine }>, BTreeSet<&'static str>> {
    grouped(network.subnets.iter().flat_map(|subnet| &subnet.routes).map(|route| (route.via.clone(), [forwarding_key(route.to)])))
}

fn native(state: &Snapshot<Deployed>, name: &Name) -> Result<String, DeploymentError> {
    let held = state.contents.servers.get(name).and_then(|allocation| allocation.immutable_id.as_ref().or(allocation.id.as_ref()));
    held.cloned().ok_or_else(|| refuse(name, "the gateway has no recorded native identity"))
}

// --- [INTERFACES]

pub(super) async fn reconcile_interface(
    scope: &Topology<'_>,
    native: &topology::Topology,
    member: &Id<{ Kind::Machine }>,
    enabled: bool,
    run: &mut Provisioning<'_, '_>,
) -> Result<bool, DeploymentError> {
    let (name, target) = (member.name(), OperationTarget::Gateway(member.clone()));
    let action = if enabled { OperationAction::Attach } else { OperationAction::Detach };
    let is_pending = run.state().journal().unsettled_for(&target, action).is_some();
    if !enabled && !is_pending && allocation(run.state(), &target)?.is_none() {
        return Ok(true);
    }
    let goal = if enabled { Goal::Stated } else { Goal::Absent };
    let group = Group { topology: native, keys: scope.keys(native, &target), identity: None, goal };
    if !is_pending && group.is_reached(group.read().await?.as_ref()) {
        return Ok(true);
    }
    let created = run.state().contents.servers.get(name).and_then(|allocation| allocation.operation.as_ref()).is_some_and(|operation| {
        let outcome = run.state().journal().get(operation).and_then(Operation::outcome);
        operation.action == OperationAction::Create && !matches!(outcome, Some(OperationOutcome::Rejected { .. }))
    });
    created.ok_or_else(|| refuse(name, "the engine cannot change forwarding on a borrowed interface"))?;
    Ok(run.converge(&run.operation(&target, action), Steps { machine: Some(member.clone()), ..group.steps() }).await?.is_ready())
}
