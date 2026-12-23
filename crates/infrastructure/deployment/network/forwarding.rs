use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::network::{Subnet, Vpc};
use zirbana::reference::{Id, Kind};
use zirbana_accounts::Progress;
use zirbana_compute::Identity;
use zirbana_compute::machines::NetworkAttachment;
use zirbana_machine::Machine;
use zirbana_machine::sysctl::{self, forwarding_key};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_virtual_networks::routes::IpForwarding;

use super::{Topology, keep, refuse, routes, segment, settled};
use crate::DeploymentError;
use crate::provisioning::{Provisioning, Resource, Steps, recorded, submission};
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

pub(super) async fn repair_guest(
    topology: &Topology<'_>,
    ssh: &zirbana_ssh::Client,
    claim: &mut Claim<'_, Deployed>,
    id: &OperationId,
    machine: &Id<{ Kind::Machine }>,
) -> Result<bool, DeploymentError> {
    let mut networks = topology.environment.networks.iter().filter(|network| network.provider.is_some());
    let Some((network, keys)) = networks.find_map(|network| Some((network, forwarded(network).remove(machine)?))) else { return Ok(false) };
    forward_guest(topology, (network, machine, keys), ssh, &mut Provisioning { claim, revision: id.revision, deadline: None }).await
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
            sysctl::reconcile(&host, &topology.owner(&network.name), &settings).await?;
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

pub(super) async fn reconcile_interfaces(topology: &Topology<'_>, attachments: &BTreeMap<Name, NetworkAttachment>, enabled: bool, run: &mut Provisioning<'_, '_>) -> Result<(), DeploymentError> {
    let mut failures = Vec::new();
    for network in &topology.environment.networks {
        for (subnet, member) in network.subnets.iter().flat_map(|subnet| subnet.machines.iter().map(move |member| (subnet, member))) {
            let Some(attachment) = attachments.get(member.name()).filter(|attachment| attachment.ip_forwarding == enabled) else { continue };
            let reconciled = Box::pin(forward_interface(topology, (network, subnet, member), Some(attachment), enabled, run)).await;
            keep(&mut failures, &network.name, reconciled)?;
        }
    }
    settled(failures)
}

pub(super) async fn repair_interface(topology: &Topology<'_>, claim: &mut Claim<'_, Deployed>, id: &OperationId, member: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
    let mut placed = topology.environment.networks.iter().flat_map(|network| network.subnets.iter().map(move |subnet| (network, subnet)));
    let Some((network, subnet)) = placed.find(|(network, subnet)| network.provider.is_some() && subnet.machines.contains(member)) else { return Ok(false) };
    let mut run = Provisioning { claim, revision: id.revision, deadline: None };
    forward_interface(topology, (network, subnet, member), None, id.action == OperationAction::Attach, &mut run).await
}

async fn forward_interface(
    topology: &Topology<'_>,
    (network, subnet, member): (&Vpc, &Subnet, &Id<{ Kind::Machine }>),
    attachment: Option<&NetworkAttachment>,
    enabled: bool,
    run: &mut Provisioning<'_, '_>,
) -> Result<bool, DeploymentError> {
    let (name, target) = (member.name(), OperationTarget::Gateway(member.clone()));
    let action = if enabled { OperationAction::Attach } else { OperationAction::Detach };
    let pending = run.state().journal().unsettled_for(&target, action).is_some();
    if !enabled && !pending && recorded::<IpForwarding>(run.state(), &target)?.is_none_or(|recorded| !recorded.enabled) {
        return Ok(true);
    }
    let Some(vpc) = topology.open(network).await? else { return Ok(false) };
    let (parent, gateway) = segment(run.state(), &network.name, subnet.cidr)?;
    attachment.is_none_or(|attachment| attachment.network == parent.id && attachment.subnet == gateway.id).ok_or_else(|| refuse(name, "the gateway subnet changed after provisioning"))?;
    let interfaces = vpc.subnet(&parent, subnet).routes(&gateway);
    let servers = run.state().contents.servers.clone();
    let machine = routes::machine(topology.environment, &servers, name)?;
    let observed = interfaces.ip_forwarding(machine).await?;
    if !pending && observed.as_ref().is_none_or(|observed| observed.enabled == enabled) {
        return Ok(true);
    }
    let created = servers.get(name).and_then(|allocation| allocation.operation.as_ref()).is_some_and(|operation| {
        let outcome = run.state().journal().get(operation).and_then(Operation::outcome);
        operation.action == OperationAction::Create && !matches!(outcome, Some(OperationOutcome::Rejected { .. }))
    });
    created.ok_or_else(|| refuse(name, "the engine cannot change forwarding on a borrowed interface"))?;
    let steps = Steps::of(
        async |_| Ok(interfaces.ip_forwarding(machine).await?),
        |found, _| found.is_some_and(|found| found.enabled == enabled),
        async |found, _| {
            let found = found.ok_or_else(|| refuse(name, "the gateway interface is gone"))?;
            Ok(submission(interfaces.set_ip_forwarding(machine, found, enabled).await?.interface, None))
        },
        async |_| Ok(Progress::Finished),
    );
    Ok(run.converge(&run.operation(&target, action), Steps { machine: Some(member.clone()), ..steps }).await?.is_ready())
}
