use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use hmac_sha256::Hash;
use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Serialize;
use validated::Validated;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::route::Ingress;
use zirbana_accounts::{Provider, Submission};
use zirbana_compute::machines::NetworkAttachment;
use zirbana_provisioning::claim::Shared;
use zirbana_provisioning::journal::Provisioning;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{OperationAction, OperationId, OperationTarget};
use zirbana_virtual_networks::nat_gateways::NatGateway;
use zirbana_virtual_networks::networks::{self, Outcome};
use zirbana_virtual_networks::peerings::Peering;
use zirbana_virtual_networks::routes::RouteTable;

use self::internet_access::InternetAccess;
use self::provider_network::ProviderNetwork;
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::errors::refused;
use crate::record::{Deployed, provisioning, recorded};

// --- [MODULES] -------------------------------------------------------------------------

pub mod connectivity;
mod forwarding;
pub mod internet_access;
mod nat;
mod peering;
mod provider_network;
mod removal;
mod routes;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Network {
    pub provider: Option<Provider>,
    pub instance: Option<networks::Network>,
    pub subnets: BTreeMap<IpNet, Option<networks::Network>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub internet_access: Option<InternetAccess>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub routes: BTreeMap<IpNet, RouteTable>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub retirements: BTreeMap<IpNet, BTreeSet<IpNet>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub peerings: BTreeMap<Name, Option<Peering>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub nat: BTreeMap<IpNet, Option<NatGateway>>,
}

#[derive(Clone, Copy)]
pub(crate) struct Topology<'deployment> {
    pub backend: &'deployment Name,
    pub environment: &'deployment Environment,
    pub accounts: &'deployment Accounts,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'deployment> Topology<'deployment> {
    fn owner(&self, network: &Name) -> String { label(format_args!("{}/{}/{network}", self.backend, self.environment.id.name())) }

    fn declared(&self, name: &Name) -> Result<&'deployment Vpc, DeploymentError> {
        self.environment.networks.iter().find(|network| network.name == *name).ok_or_else(|| refuse(name, "the environment declares no such network"))
    }

    async fn open(&self, declared: &'deployment Vpc) -> Result<Option<ProviderNetwork<'deployment>>, DeploymentError> {
        let network = ProviderNetwork::open(self.accounts, declared, self.owner(&declared.name)).await?;
        match &network {
            None if declared.subnets.iter().any(|subnet| !subnet.routes.is_empty()) => Err(refuse(&declared.name, "subnet-scoped routes need a provider")),
            _ => Ok(network),
        }
    }

    // --- [OBSERVATION]

    pub(crate) async fn observe(&self, state: Option<&Snapshot<Deployed>>, ingress: Option<&Ingress>, bound: NonZero<usize>) -> BTreeMap<Name, Result<Network, DeploymentError>> {
        stream::iter(&self.environment.networks).map(async |declared| (declared.name.clone(), self.observe_network(declared, state, ingress).await)).buffer_unordered(bound.get()).collect().await
    }

    async fn observe_network(&self, declared: &'deployment Vpc, state: Option<&Snapshot<Deployed>>, ingress: Option<&Ingress>) -> Result<Network, DeploymentError> {
        let Some(vpc) = Box::pin(self.open(declared)).await? else { return Ok(Network::default()) };
        let instance = vpc.read().await?;
        let policies = tokio::join!(nat::observe(self, &vpc), Box::pin(peering::observe(self, &vpc, instance.as_ref(), state)), internet_access::observe(self, &vpc, instance.as_ref(), ingress));
        let policies = Validated::from(policies.0).map3(policies.1.into(), policies.2.into(), |nat, peerings, internet_access| (nat, peerings, internet_access));
        let (nat, peerings, internet_access) = policies.ok().map_err(DeploymentError::observations)?;
        let retirements = state.map_or_default(|state| routes::undeclared(self.environment, &vpc, state));
        let (mut subnets, mut routes) = (BTreeMap::new(), BTreeMap::new());
        for subnet in &declared.subnets {
            let observed = match instance.as_ref().filter(|parent| parent.ready) {
                Some(parent) => {
                    let target = vpc.subnet(parent, subnet);
                    let observed = target.read().await?;
                    let is_routed = retirements.contains_key(&subnet.cidr) || !routes::destinations(self.environment, &vpc, subnet).is_empty();
                    if let Some(ready) = observed.as_ref().filter(|observed| observed.ready && is_routed) {
                        routes.insert(subnet.cidr, target.routes(ready).read().await?);
                    }
                    observed
                }
                None => None,
            };
            subnets.insert(subnet.cidr, observed);
        }
        Ok(Network { provider: Some(vpc.networks.provider()), instance, subnets, internet_access, routes, retirements, peerings, nat })
    }

    // --- [RECONCILIATION]

    pub(crate) async fn prepare(
        &self,
        planned: &BTreeMap<Name, Network>,
        ingress: Option<&Ingress>,
        run: &Provisioning<Shared<'_, '_, Deployed>>,
        bound: NonZero<usize>,
    ) -> Result<(BTreeMap<Name, NetworkAttachment>, BTreeSet<(Name, Name)>), DeploymentError> {
        for (name, observed) in self.observe(Some(&run.journal.state()), ingress, bound).await {
            (planned.get(&name) == Some(&observed?)).ok_or_else(|| refuse(&name, "the provider's network changed after planning"))?;
        }
        let provided = self.environment.networks.iter().filter(|network| network.provider.is_some());
        let memberships = grouped::<_, _, Vec<_>>(provided.flat_map(|network| network.subnets.iter().flat_map(|subnet| &subnet.machines).map(|machine| (machine.name(), [&network.name]))));
        if let Some((machine, networks)) = memberships.into_iter().find(|(_, networks)| networks.len() > 1) {
            return Err(refuse(machine, format!("subnets of {} require multiple network interfaces", networks.into_iter().format(" and "))));
        }
        let (mut attachments, mut failures) = (BTreeMap::new(), Vec::new());
        for declared in &self.environment.networks {
            let created = Box::pin(self.create(declared, planned.get(&declared.name), run)).await;
            attachments.extend(keep(&mut failures, &declared.name, created)?.into_iter().flatten());
        }
        settled(failures)?;
        let peerings = peering::reconcile(self, run).await?;
        nat::reconcile(self, planned, run).await?;
        Ok((attachments, peerings))
    }

    pub(crate) async fn admit_operators<'plan>(&self, planned: impl Iterator<Item = (&'plan Name, &'plan Network)>, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<(), DeploymentError> {
        for (name, network) in planned {
            let Some(InternetAccess { desired, .. }) = network.internet_access.as_ref().filter(|access| !access.admits_operators()) else { continue };
            let Some((vpc, instance)) = self.open(self.declared(name)?).await?.zip(network.instance.as_ref().filter(|instance| instance.ready)) else { continue };
            internet_access::reconcile(&vpc, instance, desired, run).await?;
        }
        Ok(())
    }

    async fn create(&self, declared: &'deployment Vpc, planned: Option<&Network>, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<Vec<(Name, NetworkAttachment)>, DeploymentError> {
        let Some(vpc) = self.open(declared).await? else { return Ok(Vec::new()) };
        let gateways = self.environment.networks.iter().flat_map(|network| &network.subnets).flat_map(|subnet| &subnet.routes).map(|route| &route.via).collect::<BTreeSet<_>>();
        let Some(instance) = vpc.ensure(run).await? else { return Ok(Vec::new()) };
        let (mut attachments, mut failures) = (Vec::new(), Vec::new());
        for subnet in &declared.subnets {
            let connected = vpc.subnet(&instance, subnet).ensure(run).await;
            let Some(connected) = keep(&mut failures, &declared.name, connected)?.flatten() else { continue };
            attachments.extend(subnet.machines.iter().map(|machine| {
                let ip_forwarding = gateways.contains(machine);
                (machine.name().clone(), NetworkAttachment { provider: vpc.networks.provider(), network: instance.id.clone(), subnet: connected.id.clone(), ip_forwarding })
            }));
        }
        settled(failures)?;
        if let Some(InternetAccess { desired, .. }) = planned.and_then(|planned| planned.internet_access.as_ref()) {
            internet_access::reconcile(&vpc, &instance, desired, run).await?;
        }
        Ok(attachments)
    }

    pub(crate) async fn reconcile_routes(
        &self,
        planned: &BTreeMap<Name, Network>,
        attachments: &BTreeMap<Name, NetworkAttachment>,
        connections: &BTreeMap<Name, zirbana_ssh::Client>,
        run: &Provisioning<Shared<'_, '_, Deployed>>,
    ) -> Result<(), DeploymentError> {
        forwarding::reconcile_guests(self, connections, attachments, run).await?;
        forwarding::reconcile_interfaces(self, attachments, true, run).await?;
        routes::reconcile(self, planned, attachments, run).await?;
        forwarding::reconcile_interfaces(self, attachments, false, run).await?;
        peering::retire_obsolete(self, run).await
    }

    // --- [RECOVERY]

    pub(crate) async fn repair(&self, claim: &mut Claim<'_, Deployed>, id: &OperationId, connection: Option<&zirbana_ssh::Client>) -> Result<bool, DeploymentError> {
        match &id.target {
            OperationTarget::InternetAccess(network) => internet_access::repair(self, claim, id, network).await,
            OperationTarget::SubnetRoute { network, subnet, .. } | OperationTarget::SubnetRouteTable { network, subnet } | OperationTarget::SubnetRouteAttachment { network, subnet } =>
                routes::repair(self, claim, id, (network, *subnet)).await,
            OperationTarget::Gateway(machine) => forwarding::repair_interface(self, claim, id, machine).await,
            OperationTarget::GuestForwarding(machine) => {
                let connection = connection.ok_or_else(|| refuse(machine.name(), "the recorded network gateway is unavailable"))?;
                forwarding::repair_guest(self, connection, claim, id, machine).await
            }
            OperationTarget::Nat { network, subnet } => nat::repair(self, claim, id, (network, *subnet)).await,
            OperationTarget::Peering { .. } if id.action == OperationAction::Retire => {
                let run = provisioning(claim, id.revision, None);
                let retired = peering::disconnect(self, &run, &id.target).await?;
                Ok(run.journal.operation(retired).is_some_and(|retired| run.journal.state().journal().get(&retired).is_some_and(|entry| entry.outcome().is_some())))
            }
            _ if id.action == OperationAction::Retire => Ok(false),
            OperationTarget::Peering { .. } => peering::connect(self, &provisioning(claim, id.revision, None), &id.target).await,
            OperationTarget::VirtualNetwork(network) | OperationTarget::Subnet { network, .. } => {
                let Some(vpc) = self.open(self.declared(network)?).await? else { return Ok(false) };
                let run = provisioning(claim, id.revision, None);
                match &id.target {
                    OperationTarget::Subnet { subnet: prefix, .. } => {
                        let subnet = vpc.declared_subnet(*prefix).ok_or_else(|| refused(&id.target, "is no longer declared"))?;
                        let Some(parent) = vpc.read().await?.filter(|parent| parent.ready && vpc.matches(parent)) else { return Ok(false) };
                        Ok(vpc.subnet(&parent, subnet).ensure(&run).await?.is_some())
                    }
                    _ => Ok(vpc.ensure(&run).await?.is_some()),
                }
            }
            _ => Ok(false),
        }
    }
}

// --- [EVIDENCE]

fn allocated(state: &Snapshot<Deployed>, network: &Name, target: &OperationTarget) -> Result<networks::Network, DeploymentError> {
    recorded::<networks::Network>(state, target)?.filter(|native| native.ready).ok_or_else(|| refuse(network, format!("{target} has no ready native allocation")))
}

fn segment(state: &Snapshot<Deployed>, network: &Name, subnet: IpNet) -> Result<(networks::Network, networks::Network), DeploymentError> {
    let parent = allocated(state, network, &OperationTarget::VirtualNetwork(network.clone()))?;
    Ok((parent, allocated(state, network, &OperationTarget::Subnet { network: network.clone(), subnet })?))
}

fn sent<T>(outcome: Outcome<T>, id: impl FnOnce(T) -> Option<String>) -> Submission {
    match outcome {
        Outcome::Ready(resource) => Submission { id: id(resource), operation: None },
        Outcome::Pending { resource, operation } => Submission::new(resource, operation),
    }
}

// --- [FAILURES]

fn keep<T>(failures: &mut Vec<(Name, DeploymentError)>, name: &Name, result: Result<T, DeploymentError>) -> Result<Option<T>, DeploymentError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error @ DeploymentError::Store(_)) => Err(error),
        Err(error) => {
            failures.push((name.clone(), error));
            Ok(None)
        }
    }
}

fn settled(failures: Vec<(Name, DeploymentError)>) -> Result<(), DeploymentError> {
    let failures = failures.into_iter().map(|(name, error)| (OperationTarget::VirtualNetwork(name), error)).collect();
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Provisioning(failures)))
}

fn refuse(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }

fn label(identity: fmt::Arguments<'_>) -> String {
    let digest = Hash::hash(identity.to_string().as_bytes());
    format!("n-{}", hex::encode(&digest[..12]))
}
