use core::fmt;
use core::net::{IpAddr, Ipv4Addr};
use std::collections::BTreeSet;

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use tokio::sync::OnceCell;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana_state::environment::Claim;
use zirbana_state::journal::{OperationAction, OperationId, OperationTarget};
use zirbana_virtual_networks::internet_access::{IngressRule, Protocol};
use zirbana_virtual_networks::{internet_access, networks};

use super::provider_network::ProviderNetwork;
use super::{Topology, allocated, refuse};
use crate::DeploymentError;
use crate::provisioning::{Provisioning, Steps, intent, submission};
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

pub(super) async fn reconcile(vpc: &ProviderNetwork<'_>, instance: &networks::Network, desired: &BTreeSet<IngressRule>, run: &mut Provisioning<'_, '_>) -> Result<bool, DeploymentError> {
    let target = OperationTarget::InternetAccess(vpc.declared.name.clone());
    let read = async || Ok::<_, DeploymentError>(vpc.networks.internet_access(Some(instance), &vpc.spec, &vpc.owner).await?);
    let is_open = |found: Option<&internet_access::InternetAccess>| found.is_none_or(|found| found.matches(desired));
    if run.state().journal().unsettled_for(&target, OperationAction::Apply).is_none() && is_open(read().await?.as_ref()) {
        return Ok(true);
    }
    let steps = Steps::of(
        async |_| read().await,
        |found, _| is_open(found),
        async |_, request| Ok(submission(None, vpc.networks.enable_internet_access(instance, &vpc.spec, desired, &vpc.owner, request).await?)),
        async |operation| vpc.status(operation).await,
    );
    let steps = Steps { intent: serde_json::to_value(desired)?, repeats: true, ..steps };
    Ok(run.converge(&run.operation(&target, OperationAction::Apply), steps).await?.is_ready())
}

pub(super) async fn repair(topology: &Topology<'_>, claim: &mut Claim<'_, Deployed>, id: &OperationId, network: &Name) -> Result<bool, DeploymentError> {
    let Some(vpc) = topology.open(topology.declared(network)?).await? else { return Ok(false) };
    let Some(desired) = intent::<BTreeSet<IngressRule>>(claim.state(), id)? else { return Ok(false) };
    let instance = allocated(claim.state(), network, &vpc.target())?;
    reconcile(&vpc, &instance, &desired, &mut Provisioning { claim, revision: id.revision, deadline: None }).await
}
