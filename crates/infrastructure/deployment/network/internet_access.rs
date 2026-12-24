use core::fmt;
use core::num::NonZero;
use std::collections::BTreeSet;

use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use itertools::Itertools;
use serde::Serialize;
use zirbana::names::Name;
use zirbana_compute::Observation;
use zirbana_state::environment::Claim;
use zirbana_state::journal::{OperationAction, OperationId, OperationTarget};
use zirbana_virtual_networks::internet_access::{IngressRule, Protocol};
use zirbana_virtual_networks::{internet_access, networks};

use super::provider_network::ProviderNetwork;
use super::{Topology, allocated};
use crate::DeploymentError;
use crate::provisioning::{Provisioning, Steps, intent, submission};
use crate::record::Deployed;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InternetAccess {
    pub operators: BTreeSet<IpNet>,
    pub desired: BTreeSet<IngressRule>,
    pub observed: internet_access::InternetAccess,
}

impl InternetAccess {
    pub(crate) fn admits_operators(&self) -> bool { self.desired.iter().filter(|rule| self.operators.contains(&rule.source)).all(|rule| self.observed.ready && self.admits(rule)) }

    fn admits(&self, rule: &IngressRule) -> bool { self.observed.ingress.contains(rule) || self.observed.unmanaged.contains(rule) }
}

impl fmt::Display for InternetAccess {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { operators, desired, observed } = self;
        let answered = if operators.is_empty() { "private addresses alone".to_owned() } else { operators.iter().join(", ") };
        writeln!(out, "SSH answers {answered}")?;
        desired.iter().try_for_each(|rule| writeln!(out, "  {} {rule}", if self.admits(rule) { "keep" } else { "open" }))?;
        observed.ingress.difference(desired).try_for_each(|rule| writeln!(out, "  close {rule}"))?;
        observed.unmanaged.difference(desired).try_for_each(|rule| writeln!(out, "  keep {rule}, opened by another owner"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(topology: &Topology<'_>, vpc: &ProviderNetwork<'_>, instance: Option<&networks::Network>) -> Result<Option<InternetAccess>, DeploymentError> {
    if vpc.existing().is_some() {
        return Ok(None);
    }
    let observed = vpc.networks.internet_access(instance.filter(|instance| instance.ready), &vpc.spec, &vpc.owner).await?;
    let ssh = topology.environment.public_ssh_ports(vpc.declared).map(NonZero::get).collect::<BTreeSet<_>>();
    let operators = if ssh.is_empty() { BTreeSet::new() } else { vpc.declared.operators.iter().map(IpNet::trunc).collect() };
    let everyone = [IpNet::V4(Ipv4Net::default()), IpNet::V6(Ipv6Net::default())];
    let public = crate::ingress::public_ports(topology.environment, vpc.declared).into_iter().cartesian_product(everyone);
    let desired = ssh.iter().copied().cartesian_product(operators.iter().copied()).chain(public).map(|(port, source)| IngressRule { protocol: Protocol::Tcp, port, source });
    let desired = desired.collect();
    Ok(Some(InternetAccess { operators, desired, observed }))
}

pub(super) async fn reconcile(vpc: &ProviderNetwork<'_>, instance: &networks::Network, desired: &BTreeSet<IngressRule>, run: &mut Provisioning<'_, '_>) -> Result<bool, DeploymentError> {
    let target = OperationTarget::InternetAccess(vpc.declared.name.clone());
    let read = async || {
        let access = vpc.networks.internet_access(Some(instance), &vpc.spec, &vpc.owner).await?;
        Ok::<_, DeploymentError>(Some(Observation::new(&instance.id, &instance.identity, None, access.ready, access)))
    };
    let is_open = |found: Option<&Observation<internet_access::InternetAccess>>| found.is_some_and(|found| found.observed.matches(desired));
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
