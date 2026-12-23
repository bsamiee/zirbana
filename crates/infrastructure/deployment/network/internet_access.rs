use core::fmt;
use core::net::{IpAddr, Ipv4Addr};
use std::collections::BTreeSet;

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::OnceCell;
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana_accounts::Progress;
use zirbana_state::environment::Claim;
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationTarget, Revision};
use zirbana_virtual_networks::internet_access::{IngressRule, Protocol};
use zirbana_virtual_networks::{internet_access, networks};

use super::provider_network::ProviderNetwork;
use super::{Network, Topology, allocated, allocation, evidence, finished, provider_operation, refuse};
use crate::DeploymentError;
use crate::record::Deployed;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", tag = "firewall")]
pub enum InternetAccess {
    Absent,
    Provider { operators: BTreeSet<IpNet>, desired: BTreeSet<IngressRule>, observed: internet_access::InternetAccess },
}

impl InternetAccess {
    #[must_use]
    pub fn admits_operators(&self) -> bool {
        match self {
            Self::Absent => true,
            Self::Provider { operators, desired, observed } =>
                desired.iter().filter(|rule| operators.contains(&rule.source)).all(|rule| observed.ingress.contains(rule) || observed.unmanaged.contains(rule)),
        }
    }
}

impl fmt::Display for InternetAccess {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self::Provider { operators, desired, observed } = self else { return writeln!(out, "every address reaches every port, SSH included, as the provider filters no traffic") };
        let answered = if operators.is_empty() { "private addresses alone".to_owned() } else { operators.iter().join(", ") };
        writeln!(out, "SSH answers {answered}")?;
        let held = |rule: &&IngressRule| observed.ingress.contains(rule) || observed.unmanaged.contains(rule);
        desired.iter().try_for_each(|rule| writeln!(out, "  {} {rule}", if held(&rule) { "keep" } else { "open" }))?;
        observed.ingress.difference(desired).try_for_each(|rule| writeln!(out, "  close {rule}"))?;
        observed.unmanaged.difference(desired).try_for_each(|rule| writeln!(out, "  keep {rule}, opened by another owner"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(topology: &Topology<'_>, vpc: &ProviderNetwork<'_>, instance: Option<&networks::Network>, caller: &OnceCell<IpNet>) -> Result<Option<InternetAccess>, DeploymentError> {
    if vpc.existing().is_some() {
        return Ok(None);
    }
    let Some(observed) = vpc.networks.internet_access(instance.filter(|instance| instance.ready), &vpc.spec, &vpc.owner).await? else { return Ok(Some(InternetAccess::Absent)) };
    let ssh = ssh_ports(topology.environment, vpc.declared);
    let operators = match vpc.declared.operators.as_slice() {
        _ if ssh.is_empty() => BTreeSet::new(),
        [] => BTreeSet::from([*caller.get_or_try_init(async || public_address(&vpc.declared.name).await).await?]),
        stated => stated.iter().map(IpNet::trunc).collect(),
    };
    let public = crate::ingress::public_ports(topology.environment, vpc.declared).into_iter().map(|port| (port, IpNet::V4(Ipv4Net::default())));
    let desired = ssh.iter().copied().cartesian_product(operators.iter().copied()).chain(public).map(|(port, source)| IngressRule { protocol: Protocol::Tcp, port, source });
    Ok(Some(InternetAccess::Provider { desired: desired.collect(), operators, observed }))
}

fn ssh_ports(environment: &Environment, network: &Vpc) -> BTreeSet<u16> {
    let members = network.subnets.iter().flat_map(|subnet| &subnet.machines).collect::<BTreeSet<_>>();
    let connections = environment.machines.iter().filter(|machine| members.contains(&machine.id)).filter_map(Machine::server_connection);
    connections.filter(|connection| !connection.private).map(|connection| connection.port.get()).collect()
}

async fn public_address(network: &Name) -> Result<IpNet, DeploymentError> {
    #[derive(Deserialize)]
    struct Answer {
        data: Data,
    }
    #[derive(Deserialize)]
    struct Data {
        ip: Ipv4Addr,
    }
    let asked = async {
        let client = reqwest::Client::builder().local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED)).no_proxy().build()?;
        client.get("https://stat.ripe.net/data/whats-my-ip/data.json").send().await?.error_for_status()?.json::<Answer>().await
    };
    let answer = asked.await.map_err(|error| refuse(network, format!("the public address of this computer is unknown ({error}). State who reaches SSH in the network's `operators`")))?;
    Ok(IpAddr::V4(answer.data.ip).into())
}

pub(super) async fn reconcile(
    vpc: &ProviderNetwork<'_>,
    instance: &networks::Network,
    planned: &Network,
    revision: Revision,
    claim: &mut Claim<'_, Deployed>,
    deadline: Instant,
) -> Result<(), DeploymentError> {
    let Some(InternetAccess::Provider { desired, .. }) = &planned.internet_access else { return Ok(()) };
    let name = &vpc.declared.name;
    let target = OperationTarget::InternetAccess(name.clone());
    let pending = claim
        .state()
        .journal()
        .current(&target)
        .filter(|(_, held)| held.outcome().is_none())
        .map(|(id, held)| Ok::<_, DeploymentError>((id.clone(), provider_operation(held)?.map(|(_, operation)| operation))));
    let pending = pending.transpose()?;
    if pending.is_none() && vpc.networks.internet_access(Some(instance), &vpc.spec, &vpc.owner).await?.is_none_or(|observed| observed.matches(desired)) {
        return Ok(());
    }
    let (id, mut running) = pending.unwrap_or((OperationId { revision, target, action: OperationAction::Apply }, None));
    claim.dispatch(&id, Timestamp::now(), None, evidence(&instance.identity, desired)?).await?;
    let opened = async {
        loop {
            if let Some(operation) = &running {
                finished(&vpc.networks, operation).await?;
            }
            running = vpc.networks.enable_internet_access(instance, &vpc.spec, desired, &vpc.owner, Uuid::new_v4()).await?;
            let Some(operation) = &running else { break };
            claim.receive(&id, NativeReceipt::ProviderOperation { locator: instance.id.clone(), operation: serde_json::to_value(operation)? }).await?;
        }
        Ok(claim.complete(&id, evidence(&instance.identity, desired)?, Timestamp::now()).await?)
    };
    timeout_at(deadline, opened).await.map_err(|_| refuse(name, "the network did not open to the internet before the deadline"))?
}

pub(super) async fn repair(topology: &Topology<'_>, claim: &mut Claim<'_, Deployed>, id: &OperationId, held: &Operation, network: &Name) -> Result<bool, DeploymentError> {
    let Some(vpc) = topology.open(topology.declared(network)?).await? else { return Ok(false) };
    if let Some((_, operation)) = provider_operation(held)?
        && vpc.networks.status(&operation).await? == Progress::Pending
    {
        return Ok(false);
    }
    let instance = allocated(claim.state(), network, &OperationTarget::VirtualNetwork(network.clone()))?;
    let observed = vpc.networks.internet_access(Some(&instance), &vpc.spec, &vpc.owner).await?;
    let settled = allocation::<BTreeSet<IngressRule>>(held)?.filter(|desired| observed.is_some_and(|observed| observed.matches(desired)));
    let Some(desired) = settled else { return Ok(false) };
    claim.complete(id, evidence(&instance.identity, &desired)?, Timestamp::now()).await?;
    Ok(true)
}
