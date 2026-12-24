use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::network::{Subnet, Vpc};
use zirbana::reference::{Id, Kind};
use zirbana_accounts::{Observation, Progress, Submission};
use zirbana_compute::machines::NetworkAttachment;
use zirbana_machine::Machine;
use zirbana_machine::sysctl::{self, forwarding_key};
use zirbana_provisioning::change::{Action, Key};
use zirbana_provisioning::claim::Shared;
use zirbana_provisioning::journal::Provisioning;
use zirbana_provisioning::reconciler::{Reconciler, Repetition};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_virtual_networks::routes::IpForwarding;

use super::{Topology, keep, refuse, routes, segment, settled};
use crate::DeploymentError;
use crate::record::{Deployed, provisioning, recorded};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Kernel {
    machine: String,
    keys: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [GUESTS]

pub(super) async fn reconcile_guests(
    topology: &Topology<'_>,
    connections: &BTreeMap<Name, zirbana_ssh::Client>,
    attachments: &BTreeMap<Name, NetworkAttachment>,
    run: &Provisioning<Shared<'_, '_, Deployed>>,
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
    forward_guest(topology, (network, machine, keys), ssh, &provisioning(claim, id.revision, None)).await
}

async fn forward_guest(
    topology: &Topology<'_>,
    (network, id, keys): (&Vpc, &Id<{ Kind::Machine }>, BTreeSet<&str>),
    ssh: &zirbana_ssh::Client,
    run: &Provisioning<Shared<'_, '_, Deployed>>,
) -> Result<bool, DeploymentError> {
    let (host, target) = (Machine::from(ssh.clone()), OperationTarget::GuestForwarding(id.clone()));
    let settings = keys.iter().map(|&key| (key, "1".to_owned())).collect::<BTreeMap<_, _>>();
    let state = run.journal.state();
    let machine = native(&state, id.name())?;
    let desired = Kernel { machine, keys: keys.into_iter().map(str::to_owned).collect() };
    let read = async || Ok::<_, DeploymentError>(sysctl::matches(&host, &settings).await?.then(|| Observation::new("", "", None, true, desired.clone())));
    let pending = state.journal().unsettled_for(&target, OperationAction::Attach).is_some();
    if !pending && recorded::<Kernel>(&state, &target)?.as_ref() == Some(&desired) && read().await?.is_some() {
        return Ok(true);
    }
    let kernel = Reconciler::new(
        Repetition::Conditional,
        async |_| read().await,
        |found, _| found.is_some(),
        async |_, _| {
            sysctl::reconcile(&host, &topology.owner(&network.name), &settings).await?;
            Ok(Submission { id: None, operation: None })
        },
        async |_| Ok(Progress::Finished),
    );
    Ok(kernel.converge(run, Key { address: target, action: Action::Attach }, Value::Null.into()).await?.1.is_ready())
}

fn forwarded(network: &Vpc) -> BTreeMap<Id<{ Kind::Machine }>, BTreeSet<&'static str>> {
    grouped(network.subnets.iter().flat_map(|subnet| &subnet.routes).map(|route| (route.via.clone(), [forwarding_key(route.to)])))
}

fn native(state: &Snapshot<Deployed>, name: &Name) -> Result<String, DeploymentError> {
    let held = state.contents.servers.get(name).and_then(|allocation| allocation.immutable_id.as_ref().or(allocation.id.as_ref()));
    held.cloned().ok_or_else(|| refuse(name, "the gateway has no recorded native identity"))
}

// --- [INTERFACES]

pub(super) async fn reconcile_interfaces(
    topology: &Topology<'_>,
    attachments: &BTreeMap<Name, NetworkAttachment>,
    enabled: bool,
    run: &Provisioning<Shared<'_, '_, Deployed>>,
) -> Result<(), DeploymentError> {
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
    let run = provisioning(claim, id.revision, None);
    forward_interface(topology, (network, subnet, member), None, id.action == OperationAction::Attach, &run).await
}

async fn forward_interface(
    topology: &Topology<'_>,
    (network, subnet, member): (&Vpc, &Subnet, &Id<{ Kind::Machine }>),
    attachment: Option<&NetworkAttachment>,
    enabled: bool,
    run: &Provisioning<Shared<'_, '_, Deployed>>,
) -> Result<bool, DeploymentError> {
    let (name, target) = (member.name(), OperationTarget::Gateway(member.clone()));
    let action = if enabled { OperationAction::Attach } else { OperationAction::Detach };
    let state = run.journal.state();
    let pending = state.journal().unsettled_for(&target, action).is_some();
    if !enabled && !pending && recorded::<IpForwarding>(&state, &target)?.is_none_or(|recorded| !recorded.enabled) {
        return Ok(true);
    }
    let Some(vpc) = topology.open(network).await? else { return Ok(false) };
    let (parent, gateway) = segment(&state, &network.name, subnet.cidr)?;
    attachment.is_none_or(|attachment| attachment.network == parent.id && attachment.subnet == gateway.id).ok_or_else(|| refuse(name, "the gateway subnet changed after provisioning"))?;
    let interfaces = vpc.subnet(&parent, subnet).routes(&gateway);
    let servers = &state.contents.servers;
    let machine = routes::machine(topology.environment, servers, name)?;
    let observed = interfaces.ip_forwarding(machine).await?;
    if !pending && observed.as_ref().is_none_or(|observed| observed.enabled == enabled) {
        return Ok(true);
    }
    let created = servers.get(name).and_then(|allocation| allocation.operation.as_ref()).is_some_and(|operation| {
        let outcome = state.journal().get(operation).and_then(Operation::outcome);
        operation.action == OperationAction::Create && !matches!(outcome, Some(OperationOutcome::Rejected { .. }))
    });
    created.ok_or_else(|| refuse(name, "the engine cannot change forwarding on a borrowed interface"))?;
    let forwarding = Reconciler::new(
        Repetition::Conditional,
        async |_| Ok(interfaces.ip_forwarding(machine).await?.map(|found| Observation::new(found.interface.clone(), found.interface.clone(), None, true, found))),
        |found, _| found.is_some_and(|found| found.observed.enabled == enabled),
        async |found, _| {
            let found = found.ok_or_else(|| refuse(name, "the gateway interface is gone"))?;
            Ok::<_, DeploymentError>(Submission::new(interfaces.set_ip_forwarding(machine, &found.observed, enabled).await?.interface, None))
        },
        async |_| Ok(Progress::Finished),
    );
    Ok(forwarding.converge(run, Key { address: target, action: action.into() }, Value::Null.into()).await?.1.is_ready())
}
