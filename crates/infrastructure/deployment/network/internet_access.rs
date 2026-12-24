use core::fmt;
use core::num::NonZero;
use std::collections::BTreeSet;

use ipnet::IpNet;
use itertools::Itertools;
use serde::Serialize;
use zirbana::names::Name;
use zirbana::network::INTERNET;
use zirbana::route::Ingress;
use zirbana_accounts::{Observation, Submission};
use zirbana_provisioning::change::{Action, Key};
use zirbana_provisioning::claim::{Shared, request};
use zirbana_provisioning::journal::Provisioning;
use zirbana_provisioning::reconciler::{Attempt, Reconciler, Repetition};
use zirbana_state::environment::Claim;
use zirbana_state::journal::{OperationAction, OperationId, OperationTarget};
use zirbana_virtual_networks::internet_access::{IngressRule, Protocol};
use zirbana_virtual_networks::{internet_access, networks};

use super::provider_network::ProviderNetwork;
use super::{Topology, allocated};
use crate::DeploymentError;
use crate::record::{Deployed, provisioning};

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

pub(super) async fn observe(topology: &Topology<'_>, vpc: &ProviderNetwork<'_>, instance: Option<&networks::Network>, ingress: Option<&Ingress>) -> Result<Option<InternetAccess>, DeploymentError> {
    if vpc.existing().is_some() {
        return Ok(None);
    }
    let observed = vpc.networks.internet_access(instance.filter(|instance| instance.ready), &vpc.spec, &vpc.owner).await?;
    let ssh = topology.environment.public_ssh_ports(vpc.declared).map(NonZero::get).collect::<BTreeSet<_>>();
    let operators = if ssh.is_empty() { BTreeSet::new() } else { vpc.declared.operators.iter().map(IpNet::trunc).collect() };
    let public = vpc.declared.ingress_ports(ingress).cartesian_product(INTERNET);
    let desired = ssh.iter().copied().cartesian_product(operators.iter().copied()).chain(public).map(|(port, source)| IngressRule { protocol: Protocol::Tcp, port, source });
    let desired = desired.collect();
    Ok(Some(InternetAccess { operators, desired, observed }))
}

pub(super) async fn reconcile(vpc: &ProviderNetwork<'_>, instance: &networks::Network, desired: &BTreeSet<IngressRule>, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<bool, DeploymentError> {
    let target = OperationTarget::InternetAccess(vpc.declared.name.clone());
    let read = async || {
        let access = vpc.networks.internet_access(Some(instance), &vpc.spec, &vpc.owner).await?;
        Ok::<_, DeploymentError>(Some(Observation::new(&instance.id, &instance.identity, None, access.ready, access)))
    };
    let is_open = |found: Option<&Observation<internet_access::InternetAccess>>| found.is_some_and(|found| found.observed.matches(desired));
    if run.journal.state().journal().unsettled_for(&target, OperationAction::Apply).is_none() && is_open(read().await?.as_ref()) {
        return Ok(true);
    }
    let rules = Reconciler::new(
        Repetition::Conditional,
        async |_| read().await,
        |found, _| is_open(found),
        async |_, Attempt { request, .. }| Ok(Submission { id: None, operation: vpc.networks.enable_internet_access(instance, &vpc.spec, desired, &vpc.owner, request).await? }),
        async |operation| vpc.status(operation).await,
    );
    let (_, changed) = Reconciler { advances: true, ..rules }.converge(run, Key { address: target, action: Action::Update }, serde_json::to_value(desired)?.into()).await?;
    Ok(changed.is_ready())
}

pub(super) async fn repair(topology: &Topology<'_>, claim: &mut Claim<'_, Deployed>, id: &OperationId, network: &Name) -> Result<bool, DeploymentError> {
    let Some(vpc) = topology.open(topology.declared(network)?).await? else { return Ok(false) };
    let Some(entry) = claim.state().journal().get(id) else { return Ok(false) };
    let desired = serde_path_to_error::deserialize::<_, BTreeSet<IngressRule>>(request(id, entry)?.intent.inputs)?;
    let instance = allocated(claim.state(), network, &vpc.target())?;
    reconcile(&vpc, &instance, &desired, &provisioning(claim, id.revision, None)).await
}
