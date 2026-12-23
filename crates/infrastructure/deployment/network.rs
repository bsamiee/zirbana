use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::{StreamExt, stream};
use hmac_sha256::Hash;
use ipnet::IpNet;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::OnceCell;
use tokio::time::{Instant, sleep, timeout_at};
use uuid::Uuid;
use validated::Validated;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana_accounts::{Progress, Provider, ProviderError};
use zirbana_compute::machines::NetworkAttachment;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};
use zirbana_virtual_networks::nat_gateways::NatGateway;
use zirbana_virtual_networks::networks::Networks;
use zirbana_virtual_networks::peerings::Peering;
use zirbana_virtual_networks::routes::RouteTable;
use zirbana_virtual_networks::{Outcome, networks};

use self::internet_access::InternetAccess;
use self::provider_network::ProviderNetwork;
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::record::Deployed;

// --- [MODULES] -------------------------------------------------------------------------

pub mod connectivity;
mod forwarding;
pub mod internet_access;
mod nat;
mod peering;
mod provider_network;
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

struct Resource<'network> {
    network: &'network Name,
    networks: &'network Networks,
    revision: Revision,
    target: OperationTarget,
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

    pub(crate) async fn observe(&self, state: Option<&Snapshot<Deployed>>, bound: NonZero<usize>) -> BTreeMap<Name, Result<Network, DeploymentError>> {
        let caller = OnceCell::new();
        stream::iter(&self.environment.networks).map(async |declared| (declared.name.clone(), self.observe_network(declared, state, &caller).await)).buffer_unordered(bound.get()).collect().await
    }

    async fn observe_network(&self, declared: &'deployment Vpc, state: Option<&Snapshot<Deployed>>, caller: &OnceCell<IpNet>) -> Result<Network, DeploymentError> {
        let Some(vpc) = Box::pin(self.open(declared)).await? else { return Ok(Network::default()) };
        let instance = vpc.read().await?;
        let policies = tokio::join!(nat::observe(self, &vpc), Box::pin(peering::observe(self, &vpc, instance.as_ref(), state)), internet_access::observe(self, &vpc, instance.as_ref(), caller));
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
        revision: Revision,
        claim: &mut Claim<'_, Deployed>,
        (bound, deadline): (NonZero<usize>, Instant),
    ) -> Result<(BTreeMap<Name, NetworkAttachment>, BTreeSet<(Name, Name)>), DeploymentError> {
        let observed = self.observe(Some(claim.state()), bound).await.into_iter().map(|(name, observed)| {
            let observed = observed?;
            (planned.get(&name) == Some(&observed)).ok_or_else(|| refuse(&name, "the provider's network changed after planning"))?;
            Ok((name, observed))
        });
        let observed = observed.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let provided = self.environment.networks.iter().filter(|network| network.provider.is_some());
        let memberships = grouped::<_, _, Vec<_>>(provided.flat_map(|network| network.subnets.iter().flat_map(|subnet| &subnet.machines).map(|machine| (machine.name(), [&network.name]))));
        if let Some((machine, networks)) = memberships.into_iter().find(|(_, networks)| networks.len() > 1) {
            return Err(refuse(machine, format!("subnets of {} require multiple network interfaces", networks.into_iter().format(" and "))));
        }
        let mut attachments = BTreeMap::new();
        let mut failures = Vec::new();
        for declared in &self.environment.networks {
            let snapshot = observed.get(&declared.name).ok_or_else(|| refuse(&declared.name, "no provider observation was recorded"))?;
            let created = self.create(declared, snapshot, revision, claim, deadline).await;
            attachments.extend(keep(&mut failures, &declared.name, created)?.into_iter().flatten());
        }
        settled(failures)?;
        let peerings = peering::reconcile(self, revision, claim, deadline).await?;
        nat::reconcile(self, &observed, revision, claim, deadline).await?;
        Ok((attachments, peerings))
    }

    pub(crate) async fn admit_operators<'plan>(
        &self,
        planned: impl Iterator<Item = (&'plan Name, &'plan Network)>,
        revision: Revision,
        claim: &mut Claim<'_, Deployed>,
        deadline: Instant,
    ) -> Result<(), DeploymentError> {
        for (name, network) in planned {
            let excluded = network.internet_access.as_ref().is_some_and(|access| !access.admits_operators());
            let Some((vpc, instance)) = self.open(self.declared(name)?).await?.zip(network.instance.as_ref().filter(|instance| instance.ready && excluded)) else { continue };
            internet_access::reconcile(&vpc, instance, network, revision, claim, deadline).await?;
        }
        Ok(())
    }

    async fn create(
        &self,
        declared: &'deployment Vpc,
        snapshot: &Network,
        revision: Revision,
        claim: &mut Claim<'_, Deployed>,
        deadline: Instant,
    ) -> Result<Vec<(Name, NetworkAttachment)>, DeploymentError> {
        let Some(vpc) = self.open(declared).await? else { return Ok(Vec::new()) };
        let gateways = self.environment.networks.iter().flat_map(|network| &network.subnets).flat_map(|subnet| &subnet.routes).map(|route| &route.via).collect::<BTreeSet<_>>();
        let resource = |target| Resource { network: &declared.name, networks: &vpc.networks, revision, target };
        let instance = resource(OperationTarget::VirtualNetwork(declared.name.clone()))
            .instance((snapshot.instance.clone(), vpc.existing().is_some()), |instance| vpc.matches(instance), (async |attempt| vpc.create(attempt).await, async || vpc.read().await), claim, deadline)
            .await?;
        let (mut attachments, mut failures) = (Vec::new(), Vec::new());
        for subnet in &declared.subnets {
            let requested = vpc.subnet(&instance, subnet);
            let current = match (snapshot.subnets.get(&subnet.cidr).and_then(Clone::clone), snapshot.instance.as_ref().is_some_and(|parent| parent.ready)) {
                (None, false) if requested.is_adopted() => requested.read().await?,
                (current, _) => current,
            };
            let connected = resource(OperationTarget::Subnet { network: declared.name.clone(), subnet: subnet.cidr })
                .instance((current, requested.is_adopted()), |found| requested.matches(found), (async |attempt| requested.create(attempt).await, async || requested.read().await), claim, deadline)
                .await;
            let Some(connected) = keep(&mut failures, &declared.name, connected)? else { continue };
            attachments.extend(subnet.machines.iter().map(|machine| {
                let ip_forwarding = gateways.contains(machine);
                (machine.name().clone(), NetworkAttachment { provider: vpc.networks.provider(), network: instance.id.clone(), subnet: connected.id.clone(), ip_forwarding })
            }));
        }
        settled(failures)?;
        internet_access::reconcile(&vpc, &instance, snapshot, revision, claim, deadline).await?;
        Ok(attachments)
    }

    pub(crate) async fn reconcile_routes(
        &self,
        planned: &BTreeMap<Name, Network>,
        attachments: &BTreeMap<Name, NetworkAttachment>,
        connections: &BTreeMap<Name, zirbana_ssh::Client>,
        (revision, deadline): (Revision, Instant),
        claim: &mut Claim<'_, Deployed>,
    ) -> Result<(), DeploymentError> {
        forwarding::reconcile_guests(self, connections, attachments, revision, claim).await?;
        forwarding::reconcile_interfaces(self, attachments, revision, true, claim).await?;
        Box::pin(routes::reconcile(self, planned, attachments, (revision, deadline), claim)).await?;
        forwarding::reconcile_interfaces(self, attachments, revision, false, claim).await?;
        peering::retire_obsolete(self, revision, claim, deadline).await
    }

    // --- [RECOVERY]

    pub(crate) async fn repair(&self, claim: &mut Claim<'_, Deployed>, operation: &OperationId, connection: Option<&zirbana_ssh::Client>) -> Result<bool, DeploymentError> {
        let Some(held) = claim.state().journal().get(operation).filter(|held| held.outcome().is_none()).cloned() else { return Ok(false) };
        match &operation.target {
            OperationTarget::VirtualNetwork(network) => self.repair_network(claim, operation, &held, (network, None)).await,
            OperationTarget::Subnet { network, subnet } => self.repair_network(claim, operation, &held, (network, Some(subnet))).await,
            OperationTarget::InternetAccess(network) => internet_access::repair(self, claim, operation, &held, network).await,
            OperationTarget::SubnetRoute { network, subnet, .. } | OperationTarget::SubnetRouteTable { network, subnet } | OperationTarget::SubnetRouteAttachment { network, subnet } =>
                routes::repair(self, claim, operation, &held, (network, *subnet)).await,
            OperationTarget::Gateway(machine) => forwarding::repair_interface(self, claim, operation, &held, machine).await,
            OperationTarget::GuestForwarding(machine) => {
                let connection = connection.ok_or_else(|| refuse(machine.name(), "the recorded network gateway is unavailable"))?;
                forwarding::repair_guest(self, connection, claim, operation, &held, machine).await
            }
            OperationTarget::Peering { .. } => peering::repair(self, claim, operation).await,
            OperationTarget::Nat { network, subnet } => nat::repair(self, claim, operation, &held, (network, *subnet)).await,
            _ => Ok(false),
        }
    }

    async fn repair_network(&self, claim: &mut Claim<'_, Deployed>, id: &OperationId, held: &Operation, (name, prefix): (&Name, Option<&IpNet>)) -> Result<bool, DeploymentError> {
        let (pending, prior) = (provider_operation(held)?, allocation::<networks::Network>(held)?);
        if id.action == OperationAction::Retire {
            return Ok(false);
        }
        let declared = self.declared(name)?;
        let Some(vpc) = self.open(declared).await? else { return Ok(false) };
        if let Some((_, receipt)) = &pending
            && vpc.networks.status(receipt).await? == Progress::Pending
        {
            return Ok(false);
        }
        let Some(network) = vpc.read().await?.filter(|observed| observed.ready && vpc.matches(observed)) else { return Ok(false) };
        let observed = match prefix {
            None => network,
            Some(prefix) => {
                let subnet = declared.subnets.iter().find(|subnet| subnet.cidr == *prefix).ok_or_else(|| refuse(name, format!("the operation's subnet {prefix} is missing")))?;
                let segment = vpc.subnet(&network, subnet);
                let Some(observed) = segment.read().await?.filter(|observed| observed.ready && segment.matches(observed)) else { return Ok(false) };
                observed
            }
        };
        prior
            .is_none_or(|prior| prior.identity == observed.identity && prior.id == observed.id && prior.prefixes == observed.prefixes)
            .ok_or_else(|| refuse(name, "the visible resource differs from the recorded provider receipt"))?;
        claim.complete(id, evidence(&observed.identity, &observed)?, Timestamp::now()).await?;
        Ok(true)
    }
}

impl Resource<'_> {
    fn operation(&self, action: OperationAction) -> OperationId { OperationId { revision: self.revision, target: self.target.clone(), action } }

    async fn instance(
        &self,
        (observed, adopted): (Option<networks::Network>, bool),
        matches: impl Fn(&networks::Network) -> bool,
        (create, observe): (impl AsyncFnOnce(Uuid) -> Result<Outcome<networks::Network>, ProviderError>, impl AsyncFn() -> Result<Option<networks::Network>, ProviderError>),
        claim: &mut Claim<'_, Deployed>,
        deadline: Instant,
    ) -> Result<networks::Network, DeploymentError> {
        let successful = async {
            let pending = current(claim.state(), &self.target).filter(|(_, held)| held.outcome().is_none()).map(|(_, held)| provider_operation(held)).transpose()?.flatten();
            let observed = match pending {
                Some((_, receipt)) => Some(self.wait(&observe, Some(&receipt), None).await?),
                None => observed,
            };
            let (id, outcome) = self.acquire(observed, adopted, |instance| instance.identity.clone(), create, claim).await?;
            let instance = match outcome {
                Outcome::Ready(instance) => instance,
                Outcome::Pending { operation, .. } => self.wait(&observe, Some(&operation), None).await?,
            };
            let instance = if instance.ready {
                instance
            } else {
                claim.receive(&id, evidence(&instance.identity, &instance)?).await?;
                self.wait(&observe, None, Some(&instance.identity)).await?
            };
            settle(claim, &id, self.network, (&instance.identity, &instance), matches(&instance)).await?;
            Ok(instance)
        };
        timeout_at(deadline, successful).await.map_err(|_| self.refuse("did not converge before the deadline"))?
    }

    async fn wait(
        &self,
        observe: impl AsyncFn() -> Result<Option<networks::Network>, ProviderError>,
        pending: Option<&zirbana_virtual_networks::Operation>,
        identity: Option<&str>,
    ) -> Result<networks::Network, DeploymentError> {
        let expired = match pending {
            Some(operation) => finished(self.networks, operation).await? == Progress::Expired,
            None => false,
        };
        let mut delays = ExponentialBuilder::default().with_jitter().without_max_times().build();
        loop {
            match observe().await? {
                Some(instance) => {
                    identity.is_none_or(|identity| identity == instance.identity).ok_or_else(|| self.refuse("has a different native identity"))?;
                    if instance.ready {
                        break Ok(instance);
                    }
                }
                None if expired => break Err(self.refuse("could not be observed after its provider operation expired")),
                None => (),
            }
            sleep(delays.next().unwrap_or_default()).await;
        }
    }

    async fn acquire<T>(
        &self,
        observed: Option<T>,
        adopted: bool,
        identity: impl Fn(&T) -> String,
        create: impl AsyncFnOnce(Uuid) -> Result<Outcome<T>, ProviderError>,
        claim: &mut Claim<'_, Deployed>,
    ) -> Result<(OperationId, Outcome<T>), DeploymentError> {
        let action = if adopted { OperationAction::Adopt } else { OperationAction::Create };
        let id = match (current(claim.state(), &self.target), observed) {
            (Some((id, held)), Some(observed)) => {
                let owned = id.action == action || id.action == OperationAction::Resize && claim.state().journal().iter().any(|(earlier, _)| earlier.target == self.target && earlier.action == action);
                owned.ok_or_else(|| self.refuse("has a different ownership mode from the recorded state"))?;
                return if owns(held, &identity(&observed)) { Ok((id.clone(), Outcome::Ready(observed))) } else { Err(self.refuse("does not identify the recorded native resource")) };
            }
            (None, Some(observed)) if adopted => {
                let id = self.operation(action);
                claim.intend(&id, Timestamp::now(), None).await?;
                return Ok((id, Outcome::Ready(observed)));
            }
            (None, Some(_)) => return Err(self.refuse("is visible without recorded ownership")),
            (None, None) if adopted => return Err(self.refuse("was not found at its declared native identity")),
            (None, None) => self.operation(action),
            (Some((id, held)), None) if id.action == action && !adopted && held.outcome().is_none() && held.receipts().is_empty() => id.clone(),
            (Some(_), None) => return Err(self.refuse("could not be observed. Resolve the earlier operation before requesting a replacement")),
        };
        let attempt = claim.intend(&id, Timestamp::now(), None).await?;
        let requested = answered(claim, &id, create(attempt).await).await?;
        if let Outcome::Pending { resource, operation } = &requested {
            claim.receive(&id, NativeReceipt::ProviderOperation { locator: resource.clone(), operation: serde_json::to_value(operation)? }).await?;
        }
        Ok((id, requested))
    }

    fn refuse(&self, reason: &str) -> DeploymentError { refuse(self.network, format!("{} {reason}", self.target)) }
}

// --- [EVIDENCE]

async fn settle(claim: &mut Claim<'_, Deployed>, id: &OperationId, network: &Name, (identity, value): (&str, &impl Serialize), ready: bool) -> Result<(), DeploymentError> {
    let refused = |reason: &str| refuse(network, format!("{} {reason}", id.target));
    let unready = "has no ready native resource matching the declaration";
    match claim.state().journal().get(id).and_then(Operation::outcome) {
        Some(OperationOutcome::Applied) => ready.ok_or_else(|| refused(unready)),
        Some(OperationOutcome::Rejected { reason }) => Err(refused(reason)),
        None if ready => Ok(claim.complete(id, evidence(identity, value)?, Timestamp::now()).await?),
        None => {
            claim.receive(id, evidence(identity, value)?).await?;
            Err(refused(unready))
        }
    }
}

async fn finished(networks: &Networks, operation: &zirbana_virtual_networks::Operation) -> Result<Progress, ProviderError> {
    let mut delays = ExponentialBuilder::default().with_jitter().without_max_times().build();
    loop {
        match networks.status(operation).await? {
            Progress::Pending => sleep(delays.next().unwrap_or_default()).await,
            settled => break Ok(settled),
        }
    }
}

fn evidence(identity: &str, value: &impl Serialize) -> Result<NativeReceipt, DeploymentError> {
    Ok(NativeReceipt::ProviderAllocation { identity: identity.to_owned(), receipt: serde_json::to_value(value)? })
}

fn owns(held: &Operation, identity: &str) -> bool {
    match held.receipts().last() {
        Some(NativeReceipt::ProviderAllocation { identity: recorded, .. }) => recorded == identity,
        Some(NativeReceipt::ProviderOperation { .. }) | None => held.outcome().is_none(),
        Some(_) => false,
    }
}

fn provider_operation(held: &Operation) -> Result<Option<(&str, zirbana_virtual_networks::Operation)>, DeploymentError> {
    match held.receipts().last() {
        Some(NativeReceipt::ProviderOperation { locator, operation }) => Ok(Some((locator, serde_path_to_error::deserialize(operation)?))),
        _ => Ok(None),
    }
}

<<<<<<< /home/bardiasamiee/Developer/zirbana/.cache/rebuild/scratch/definition/tree/crates/infrastructure/deployment/network.rs
fn latest<'state>(state: &'state Snapshot<Deployed>, target: &OperationTarget) -> Option<(&'state OperationId, &'state Operation)> { state.journal().latest(target) }
||||||| /home/bardiasamiee/Developer/zirbana/.cache/rebuild/scratch/definition/base/crates/infrastructure/deployment/network.rs
fn latest<'state>(state: &'state Snapshot, target: &OperationTarget) -> Option<(&'state OperationId, &'state Operation)> { state.journal().latest(target) }
=======
async fn answered<T, E>(claim: &mut Claim<'_>, id: &OperationId, answer: Result<T, E>) -> Result<T, DeploymentError>
where DeploymentError: From<E> {
    let error = match answer.map_err(DeploymentError::from) {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    if let DeploymentError::Account(source) = &error
        && source.rejected()
    {
        claim.finish(id, OperationOutcome::Rejected { reason: source.to_string() }, Timestamp::now()).await?;
    }
    Err(error)
}
>>>>>>> /tmp/tmp.GSH8beoKv6

<<<<<<< /home/bardiasamiee/Developer/zirbana/.cache/rebuild/scratch/definition/tree/crates/infrastructure/deployment/network.rs
fn current<'state>(state: &'state Snapshot<Deployed>, target: &OperationTarget) -> Option<(&'state OperationId, &'state Operation)> {
    latest(state, target).filter(|(id, held)| id.action != OperationAction::Retire || held.outcome() != Some(&OperationOutcome::Applied))
||||||| /home/bardiasamiee/Developer/zirbana/.cache/rebuild/scratch/definition/base/crates/infrastructure/deployment/network.rs
fn current<'state>(state: &'state Snapshot, target: &OperationTarget) -> Option<(&'state OperationId, &'state Operation)> {
    latest(state, target).filter(|(id, held)| id.action != OperationAction::Retire || held.outcome() != Some(&OperationOutcome::Applied))
=======
fn current<'state>(state: &'state Snapshot, target: &OperationTarget) -> Option<(&'state OperationId, &'state Operation)> {
    let standing = state.journal().latest_where(target, |_, held| !matches!(held.outcome(), Some(OperationOutcome::Rejected { .. })));
    standing.filter(|(id, held)| id.action != OperationAction::Retire || held.outcome().is_none())
>>>>>>> /tmp/tmp.GSH8beoKv6
}

fn allocation<T: DeserializeOwned>(held: &Operation) -> Result<Option<T>, DeploymentError> {
    let recorded = held.receipts().iter().rev().find_map(|receipt| match receipt {
        NativeReceipt::ProviderAllocation { receipt, .. } => Some(receipt),
        _ => None,
    });
    Ok(recorded.map(serde_path_to_error::deserialize).transpose()?)
}

fn retained<T: DeserializeOwned>(state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<T>, DeploymentError> {
    current(state, target).map(|(_, held)| allocation(held)).transpose().map(Option::flatten)
}

fn allocated(state: &Snapshot<Deployed>, network: &Name, target: &OperationTarget) -> Result<networks::Network, DeploymentError> {
    retained::<networks::Network>(state, target)?.filter(|native| native.ready).ok_or_else(|| refuse(network, format!("{target} has no ready native allocation")))
}

fn segment(state: &Snapshot<Deployed>, network: &Name, subnet: IpNet) -> Result<(networks::Network, networks::Network), DeploymentError> {
    let parent = allocated(state, network, &OperationTarget::VirtualNetwork(network.clone()))?;
    Ok((parent, allocated(state, network, &OperationTarget::Subnet { network: network.clone(), subnet })?))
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

fn settled(failures: Vec<(Name, DeploymentError)>) -> Result<(), DeploymentError> { NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Networks(failures))) }

fn refuse(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }

fn label(identity: fmt::Arguments<'_>) -> String {
    let digest = Hash::hash(identity.to_string().as_bytes());
    format!("n-{}", hex::encode(&digest[..12]))
}
