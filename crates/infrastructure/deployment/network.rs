use core::fmt;
use core::num::NonZero;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use hmac_sha256::Hash;
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::time::Instant;
use uuid::Uuid;
use validated::Validated;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::route::Visibility;
use zirbana_accounts::{Progress, Provider, ProviderError};
use zirbana_compute::machines::NetworkAttachment;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::unit::Revision;
use zirbana_virtual_networks::nat_gateways::NatGateway;
use zirbana_virtual_networks::peerings::Peering;
use zirbana_virtual_networks::routes::RouteTable;
use zirbana_virtual_networks::{Outcome, networks};

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::network::provider_network::{ProviderNetwork, droplet_routes};

// --- [OBSERVATIONS] --------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Network {
    pub provider: Option<Provider>,
    pub instance: Option<networks::Network>,
    pub subnets: BTreeMap<IpNet, Option<networks::Network>>,
    pub routes: BTreeMap<IpNet, BTreeSet<zirbana_virtual_networks::routes::digitalocean::Route>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub retirements: BTreeMap<IpNet, BTreeSet<IpNet>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub cloud_routes: BTreeMap<IpNet, RouteTable>,
    #[serde(skip_serializing_if = "Policies::empty")]
    pub policies: Policies,
}

pub(crate) async fn observe(backend: &Name, environment: &Environment, accounts: &Accounts, state: Option<&Snapshot>, bound: NonZero<usize>) -> BTreeMap<Name, Result<Network, DeploymentError>> {
    let tracked = state.into_iter().flat_map(routes::tracked).map(|(network, subnet, destination)| ((network, subnet), destination)).into_group_map();
    stream::iter(&environment.networks)
        .map(async |declared| {
            let name = ownership(backend, environment, declared);
            let observed = async {
                let vpc = request(accounts, declared, name).await?;
                let instance = match &vpc {
                    Some(vpc) => vpc.read().await?,
                    None => None,
                };
                let (nat, peerings) =
                    tokio::join!(digitalocean::observe(backend, environment, declared, accounts), Box::pin(peering::observe(backend, environment, accounts, declared, instance.as_ref(), state)),);
                let policies = Validated::from(nat).map2(peerings.into(), |nat, peerings| Policies { peerings, nat }).ok().map_err(DeploymentError::observations)?;
                let mut subnets = BTreeMap::new();
                let mut routes = BTreeMap::new();
                let mut cloud_routes = BTreeMap::new();
                let mut retirements = BTreeMap::new();
                for subnet in &declared.subnets {
                    let removed = vpc
                        .as_ref()
                        .filter(|scope| scope.provider() == Provider::Digitalocean)
                        .and_then(|_| tracked.get(&(&declared.name, subnet.cidr)))
                        .into_iter()
                        .flatten()
                        .copied()
                        .filter(|destination| !subnet.routes.iter().any(|route| route.to == *destination) && (*destination != IpNet::V4(Ipv4Net::default()) || subnet.nat.is_none()))
                        .collect::<BTreeSet<_>>();

                    let observed = match (&vpc, &instance) {
                        (Some(vpc), Some(parent)) if parent.ready => {
                            let target = vpc.subnet(parent, subnet);
                            let observed = target.read().await?;
                            if let Some(observed) = observed.as_ref().filter(|observed| observed.ready) {
                                if let Some(tables) = target.routes(observed) {
                                    cloud_routes.insert(subnet.cidr, tables.read().await?);
                                } else if (!subnet.routes.is_empty() || subnet.nat.is_some() || !removed.is_empty())
                                    && let Some(droplets) = droplet_routes(&vpc.networks, parent, observed)?
                                {
                                    routes.insert(subnet.cidr, droplets.list().await?);
                                }
                            }
                            observed
                        }
                        _ => None,
                    };
                    if !removed.is_empty() {
                        retirements.insert(subnet.cidr, removed);
                    }
                    subnets.insert(subnet.cidr, observed);
                }
                Ok(Network { provider: vpc.as_ref().map(ProviderNetwork::provider), instance, subnets, routes, retirements, cloud_routes, policies })
            }
            .await;
            (declared.name.clone(), observed)
        })
        .buffer_unordered(bound.get())
        .collect()
        .await
}

// --- [RECONCILIATION] ------------------------------------------------------------------

pub(crate) async fn prepare(
    backend: &Name,
    environment: &Environment,
    accounts: &Accounts,
    planned: &BTreeMap<Name, Network>,
    revision: Revision,
    claim: &mut Claim<'_>,
    (bound, deadline): (NonZero<usize>, Instant),
) -> Result<(BTreeMap<Name, NetworkAttachment>, BTreeSet<(Name, Name)>), DeploymentError> {
    let observed = observe(backend, environment, accounts, Some(claim.state()), bound)
        .await
        .into_iter()
        .map(|(name, observed)| {
            let observed = observed?;
            (planned.get(&name) == Some(&observed)).ok_or_else(|| refuse(&name, "the provider's network or subnet observations changed after planning"))?;
            Ok((name, observed))
        })
        .collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
    let gateways = environment
        .networks
        .iter()
        .filter(|network| network.provider.is_some())
        .flat_map(|network| &network.subnets)
        .flat_map(|subnet| &subnet.routes)
        .map(|route| route.via.name())
        .collect::<BTreeSet<_>>();
    let mut attachments = BTreeMap::new();
    let mut owners = BTreeMap::<_, _>::new();
    for network in environment.networks.iter().filter(|network| network.provider.is_some()) {
        for machine in network.subnets.iter().flat_map(|subnet| &subnet.machines) {
            match owners.entry(machine.name()) {
                Entry::Vacant(unassigned) => {
                    unassigned.insert(&network.name);
                }
                Entry::Occupied(prior) => return Err(refuse(machine.name(), format!("subnet memberships in {} and {} require multiple network interfaces", prior.get(), network.name))),
            }
        }
    }
    let mut failures = Vec::new();
    for declared in &environment.networks {
        let owner = ownership(backend, environment, declared);
        let result = async {
            let Some(vpc) = request(accounts, declared, owner).await? else { return Ok(()) };
            let snapshot = observed.get(&declared.name).ok_or_else(|| refuse(&declared.name, "no provider observation was recorded"))?;
            let target = OperationTarget::VirtualNetwork(declared.name.clone());
            let instance = Resource { network: &declared.name, revision, target }
                .instance(
                    (snapshot.instance.clone(), vpc.existing().is_some()),
                    vpc.provider(),
                    |instance| vpc.matches(instance),
                    (async |attempt| vpc.create(attempt).await, async |receipt| vpc.status(receipt).await, async || vpc.read().await),
                    claim,
                    deadline,
                )
                .await?;
            let mut refusals = Vec::new();
            for subnet in &declared.subnets {
                let requested = vpc.subnet(&instance, subnet);
                let child = OperationTarget::Subnet { network: declared.name.clone(), subnet: subnet.cidr };
                let current = match (snapshot.subnets.get(&subnet.cidr).and_then(Clone::clone), snapshot.instance.as_ref().is_some_and(|parent| parent.ready)) {
                    (None, false) if requested.is_adopted() => requested.read().await?,
                    (current, _) => current,
                };
                let result = Resource { network: &declared.name, revision, target: child }
                    .instance(
                        (current, requested.is_adopted()),
                        vpc.provider(),
                        |found| requested.matches(found),
                        (async |attempt| requested.create(attempt).await, async |receipt| requested.status(receipt).await, async || requested.read().await),
                        claim,
                        deadline,
                    )
                    .await;
                match result {
                    Ok(connected) => attachments.extend(subnet.machines.iter().map(|machine| {
                        (
                            machine.name().clone(),
                            NetworkAttachment { provider: vpc.provider(), network: instance.id.clone(), subnet: connected.id.clone(), ip_forwarding: gateways.contains(machine.name()) },
                        )
                    })),
                    Err(error @ DeploymentError::Store(_)) => return Err(error),
                    Err(error) => refusals.push((declared.name.clone(), error)),
                }
            }
            NEVec::try_from_vec(refusals).map_or(Ok(()), |refusals| Err(DeploymentError::Networks(refusals)))?;
            if vpc.existing().is_none() {
                let opened = vpc.enable_internet_access(&instance, public_ports(environment, declared));
                tokio::time::timeout_at(deadline, opened).await.map_err(|_| refuse(&declared.name, "the network did not open to the internet before the deadline"))??;
            }
            Ok(())
        }
        .await;
        match result {
            Ok(()) => (),
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(error) => failures.push((declared.name.clone(), error)),
        }
    }
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Networks(failures)))?;
    let peerings = peering::reconcile(backend, environment, accounts, revision, claim, deadline).await?;
    digitalocean::reconcile(backend, environment, accounts, &observed, revision, claim).await?;
    Ok((attachments, peerings))
}

fn public_ports(environment: &Environment, network: &Vpc) -> BTreeSet<u16> {
    let members = network.subnets.iter().flat_map(|subnet| &subnet.machines).collect::<BTreeSet<_>>();
    let connections = environment.machines.iter().filter(|machine| members.contains(&machine.id)).filter_map(Machine::server_connection);
    let serves = environment.routes.iter().any(|route| route.visibility == Visibility::Public && route.edge.is_none());
    connections.filter(|connection| !connection.private).map(|connection| connection.port.get()).chain(serves.then_some([80, 443]).into_iter().flatten()).collect()
}

struct Resource<'network> {
    network: &'network Name,
    revision: Revision,
    target: OperationTarget,
}

impl Resource<'_> {
    fn operation(&self, action: OperationAction) -> OperationId { OperationId { revision: self.revision, target: self.target.clone(), action } }

    async fn instance(
        &self,
        (observed, adopted): (Option<networks::Network>, bool),
        provider: Provider,
        matches: impl Fn(&networks::Network) -> bool,
        (create, status, observe): (
            impl AsyncFnOnce(Uuid) -> Result<Outcome<networks::Network>, ProviderError>,
            impl AsyncFn(&zirbana_virtual_networks::Operation) -> Result<Progress, ProviderError>,
            impl AsyncFn() -> Result<Option<networks::Network>, ProviderError>,
        ),
        claim: &mut Claim<'_>,
        deadline: Instant,
    ) -> Result<networks::Network, DeploymentError> {
        let successful = async {
            let waited = match latest(claim.state(), &self.target).filter(|(_, operation)| operation.outcome().is_none()).map(|(_, operation)| provider_operation(operation)).transpose()?.flatten() {
                Some((_, receipt)) => Some(self.wait(&status, &observe, Some(&receipt), None).await?),
                None => None,
            };
            let check_pending = waited.is_none();
            let observed = waited.or(observed);
            let (id, outcome) = self
                .acquire_step(
                    observed,
                    adopted,
                    provider,
                    |instance: &networks::Network| instance.identity.clone(),
                    (create, async |operation: &zirbana_virtual_networks::Operation| if check_pending { status(operation).await } else { Ok(Progress::Finished) }),
                    claim,
                )
                .await?;
            let instance = match outcome {
                Outcome::Ready(instance) => instance,
                Outcome::Pending { operation, .. } => self.wait(&status, &observe, Some(&operation), None).await?,
            };
            let instance = if instance.ready {
                instance
            } else {
                receive(claim, &id, instance.identity.clone(), &instance).await?;
                self.wait(&status, &observe, None, Some(&instance.identity)).await?
            };
            self.settle(&id, instance.identity.clone(), &instance, matches(&instance), claim).await?;
            Ok(instance)
        };
        tokio::time::timeout_at(deadline, successful).await.map_err(|_| self.refuse("did not converge before the deadline"))?
    }

    async fn wait(
        &self,
        status: impl AsyncFn(&zirbana_virtual_networks::Operation) -> Result<Progress, ProviderError>,
        observe: impl AsyncFn() -> Result<Option<networks::Network>, ProviderError>,
        mut pending: Option<&zirbana_virtual_networks::Operation>,
        identity: Option<&str>,
    ) -> Result<networks::Network, DeploymentError> {
        use backon::{BackoffBuilder, ExponentialBuilder};
        let mut delays = ExponentialBuilder::default().with_jitter().without_max_times().build();
        loop {
            let expired = match pending {
                Some(receipt) => match status(receipt).await? {
                    Progress::Pending => None,
                    Progress::Finished => {
                        pending = None;
                        Some(None)
                    }
                    Progress::Expired => {
                        pending = None;
                        Some(Some(receipt))
                    }
                },
                None => Some(None),
            };
            if let Some(expired) = expired {
                match observe().await? {
                    Some(instance) => {
                        identity.is_none_or(|identity| identity == instance.identity).ok_or_else(|| self.refuse("has a different native identity"))?;
                        if instance.ready {
                            return Ok(instance);
                        }
                    }
                    None =>
                        if let Some(receipt) = expired {
                            return Err(self.refuse(&format!("could not be observed after provider operation {receipt} expired")));
                        },
                }
            }
            let delay = delays.next().ok_or_else(|| self.refuse("is pending at its provider"))?;
            tokio::time::sleep(delay).await;
        }
    }

    async fn acquire<T>(
        &self,
        observed: Option<T>,
        adopted: bool,
        provider: Provider,
        identity: impl Fn(&T) -> String,
        (create, status): (impl AsyncFnOnce(Uuid) -> Result<Outcome<T>, ProviderError>, impl AsyncFnOnce(&zirbana_virtual_networks::Operation) -> Result<Progress, ProviderError>),
        claim: &mut Claim<'_>,
    ) -> Result<(OperationId, T), DeploymentError> {
        match self.acquire_step(observed, adopted, provider, identity, (create, status), claim).await? {
            (id, Outcome::Ready(value)) => Ok((id, value)),
            (_, Outcome::Pending { resource, operation }) => Err(refuse(self.network, format!("{} is awaiting provider operation {operation} for {resource}", self.target))),
        }
    }

    async fn acquire_step<T>(
        &self,
        observed: Option<T>,
        adopted: bool,
        provider: Provider,
        identity: impl Fn(&T) -> String,
        (create, status): (impl AsyncFnOnce(Uuid) -> Result<Outcome<T>, ProviderError>, impl AsyncFnOnce(&zirbana_virtual_networks::Operation) -> Result<Progress, ProviderError>),
        claim: &mut Claim<'_>,
    ) -> Result<(OperationId, Outcome<T>), DeploymentError> {
        let action = if adopted { OperationAction::Adopt } else { OperationAction::Create };
        let prior = latest(claim.state(), &self.target);
        if let Some((_, held)) = prior
            && held.outcome().is_none()
            && let Some((locator, receipt)) = provider_operation(held)?
            && status(&receipt).await? == Progress::Pending
        {
            return Err(self.refuse(&format!("is pending at {provider} for {locator} ({receipt})")));
        }
        match (prior, observed) {
            (Some((id, held)), Some(observed)) => {
                let owned = id.action == action || id.action == OperationAction::Resize && claim.state().journal().iter().any(|(earlier, _)| earlier.target == self.target && earlier.action == action);
                owned.ok_or_else(|| self.refuse("has a different ownership mode from the recorded state"))?;
                match held.receipts().last() {
                    Some(NativeReceipt::ProviderAllocation { identity: held, .. }) if *held == identity(&observed) => Ok((id.clone(), Outcome::Ready(observed))),
                    Some(NativeReceipt::ProviderOperation { .. }) if held.outcome().is_none() => Ok((id.clone(), Outcome::Ready(observed))),
                    None if id.revision == self.revision && held.outcome().is_none() => Ok((id.clone(), Outcome::Ready(observed))),
                    _ => Err(self.refuse("does not identify the recorded native resource")),
                }
            }
            (None, Some(observed)) if adopted => {
                let id = self.operation(action);
                claim.intend(&id, Timestamp::now(), None).await?;
                Ok((id, Outcome::Ready(observed)))
            }
            (None, Some(_)) => Err(self.refuse("is visible without recorded ownership")),
            (Some((id, held)), None) if provider == Provider::Google && id.revision == self.revision && id.action == action && !adopted && held.outcome().is_none() && held.receipts().is_empty() => {
                let id = id.clone();
                let requested = create(held.request()).await?;
                let outcome = pending_outcome(claim, &id, requested).await?;
                Ok((id, outcome))
            }
            (Some(_), None) => Err(self.refuse("could not be observed. Resolve the earlier operation before requesting a replacement")),
            (None, None) if adopted => Err(self.refuse("was not found at its declared native identity")),
            (None, None) => {
                let id = self.operation(action);
                let attempt = claim.intend(&id, Timestamp::now(), None).await?;
                let requested = create(attempt).await?;
                let outcome = pending_outcome(claim, &id, requested).await?;
                Ok((id, outcome))
            }
        }
    }

    async fn settle(&self, id: &OperationId, identity: String, evidence: &impl Serialize, ready: bool, claim: &mut Claim<'_>) -> Result<(), DeploymentError> {
        let outcome = claim.state().journal().get(id).and_then(Operation::outcome);
        match outcome {
            Some(OperationOutcome::Applied) => ready.ok_or_else(|| self.refuse("has no ready native resource matching the declaration")),
            Some(OperationOutcome::Rejected { reason }) => Err(self.refuse(reason)),
            None if ready => Ok(claim.complete(id, NativeReceipt::ProviderAllocation { identity, receipt: serde_json::to_value(evidence)? }, Timestamp::now()).await?),
            None => {
                receive(claim, id, identity, evidence).await?;
                Err(self.refuse("has no ready native resource matching the declaration"))
            }
        }
    }

    fn refuse(&self, reason: &str) -> DeploymentError { refuse(self.network, format!("{} {reason}", self.target)) }
}

async fn receive(claim: &mut Claim<'_>, id: &OperationId, identity: String, evidence: &impl Serialize) -> Result<(), DeploymentError> {
    Ok(claim.receive(id, NativeReceipt::ProviderAllocation { identity, receipt: serde_json::to_value(evidence)? }).await?)
}

async fn pending_outcome<T>(claim: &mut Claim<'_>, id: &OperationId, outcome: Outcome<T>) -> Result<Outcome<T>, DeploymentError> {
    if let Outcome::Pending { resource, operation } = &outcome {
        claim.receive(id, NativeReceipt::ProviderOperation { locator: resource.clone(), operation: serde_json::to_value(operation)? }).await?;
    }
    Ok(outcome)
}

async fn completed<T>(claim: &mut Claim<'_>, id: &OperationId, network: &Name, outcome: Outcome<T>) -> Result<T, DeploymentError> {
    match pending_outcome(claim, id, outcome).await? {
        Outcome::Ready(value) => Ok(value),
        Outcome::Pending { resource, operation } => Err(refuse(network, format!("{} is awaiting provider operation {operation} for {resource}", id.target))),
    }
}

fn provider_operation(held: &Operation) -> Result<Option<(&str, zirbana_virtual_networks::Operation)>, DeploymentError> {
    match held.receipts().last() {
        Some(NativeReceipt::ProviderOperation { locator, operation }) => Ok(Some((locator, serde_path_to_error::deserialize(operation)?))),
        _ => Ok(None),
    }
}

pub(crate) async fn repair(
    backend: &Name,
    environment: &Environment,
    accounts: &Accounts,
    claim: &mut Claim<'_>,
    operation: &OperationId,
    connection: Option<&zirbana_ssh::Client>,
) -> Result<bool, DeploymentError> {
    let (name, prefix) = match &operation.target {
        OperationTarget::VirtualNetwork(name) => (name, None),
        OperationTarget::Subnet { network, subnet } => (network, Some(subnet)),
        OperationTarget::SubnetRoute { network, subnet, destination } => match environment.networks.iter().find(|declared| declared.name == *network).and_then(|declared| declared.provider.as_ref()) {
            Some(zirbana::network::Provider::Digitalocean { .. }) => return routes::repair(environment, accounts, claim, operation, network, *subnet, *destination).await,
            Some(_) => return cloud::repair(backend, environment, accounts, claim, operation).await,
            None => return Ok(false),
        },
        OperationTarget::SubnetRouteTable { .. } | OperationTarget::SubnetRouteAttachment { .. } | OperationTarget::Gateway(_) =>
            return cloud::repair(backend, environment, accounts, claim, operation).await,
        OperationTarget::Peering { .. } => return peering::repair(backend, environment, accounts, claim, operation).await,
        OperationTarget::Nat { .. } => return digitalocean::repair(backend, environment, accounts, claim, operation).await,
        OperationTarget::GuestForwarding(machine) => {
            let connection = connection.ok_or_else(|| refuse(machine.name(), "the recorded network gateway is unavailable"))?;
            return forwarding::repair(backend, environment, connection, operation, claim).await;
        }
        _ => return Ok(false),
    };
    let Some(held) = claim.state().journal().get(operation).filter(|held| held.outcome().is_none()) else { return Ok(false) };
    if operation.action == OperationAction::Retire {
        return Ok(false);
    }
    let pending = provider_operation(held)?;
    let prior = match held.receipts().iter().rev().find_map(|receipt| match receipt {
        NativeReceipt::ProviderAllocation { identity, receipt } => Some((identity, receipt)),
        _ => None,
    }) {
        Some((identity, receipt)) => Some((identity, serde_path_to_error::deserialize::<_, networks::Network>(receipt)?)),
        None if pending.is_some() => None,
        None => return Ok(false),
    };
    let declared = environment.networks.iter().find(|network| network.name == *name).ok_or_else(|| refuse(name, "the operation's declared network is missing"))?;
    let owner = ownership(backend, environment, declared);
    let Some(vpc) = request(accounts, declared, owner).await? else { return Ok(false) };
    if let (None, Some((_, receipt))) = (prefix, &pending)
        && vpc.status(receipt).await? == Progress::Pending
    {
        return Ok(false);
    }
    let Some(network) = vpc.read().await?.filter(|observed| observed.ready && vpc.matches(observed)) else { return Ok(false) };
    let observed = match prefix {
        None => network,
        Some(prefix) => {
            let subnet = declared.subnets.iter().find(|subnet| subnet.cidr == *prefix).ok_or_else(|| refuse(name, format!("the operation's subnet {prefix} is missing")))?;
            let segment = vpc.subnet(&network, subnet);
            if let Some((_, receipt)) = &pending
                && segment.status(receipt).await? == Progress::Pending
            {
                return Ok(false);
            }
            let Some(observed) = segment.read().await?.filter(|observed| observed.ready && segment.matches(observed)) else { return Ok(false) };
            observed
        }
    };
    if prior.is_none_or(|(identity, prior)| *identity == observed.identity && prior.id == observed.id && prior.prefixes == observed.prefixes) {
        let evidence = NativeReceipt::ProviderAllocation { identity: observed.identity.clone(), receipt: serde_json::to_value(&observed)? };
        claim.complete(operation, evidence, Timestamp::now()).await?;
        Ok(true)
    } else {
        Err(refuse(name, "the visible resource differs from the recorded provider receipt"))
    }
}

fn latest<'state>(state: &'state Snapshot, target: &OperationTarget) -> Option<(&'state OperationId, &'state Operation)> { state.journal().latest(target) }

fn retained<T: DeserializeOwned>(state: &Snapshot, target: &OperationTarget) -> Result<Option<T>, DeploymentError> {
    let recorded = latest(state, target).and_then(|(_, operation)| match operation.receipts().last() {
        Some(NativeReceipt::ProviderOperation { .. }) => operation.receipts().iter().rev().find(|receipt| matches!(receipt, NativeReceipt::ProviderAllocation { .. })),
        last => last,
    });
    match recorded {
        Some(NativeReceipt::ProviderAllocation { receipt, .. }) => serde_path_to_error::deserialize(receipt).map(Some).map_err(DeploymentError::from),
        _ => Ok(None),
    }
}

// --- [IDENTITY] ------------------------------------------------------------------------

fn ownership(backend: &Name, environment: &Environment, network: &Vpc) -> String { label(format_args!("{backend}/{}/{}", environment.id.name(), network.name)) }

fn label(identity: fmt::Arguments<'_>) -> String {
    let digest = Hash::hash(identity.to_string().as_bytes());
    format!("n-{}", hex::encode(&digest[..12]))
}

async fn request<'definition>(accounts: &Accounts, declared: &'definition Vpc, owner: String) -> Result<Option<ProviderNetwork<'definition>>, DeploymentError> {
    let network = ProviderNetwork::open(accounts, declared, owner).await?;
    match &network {
        Some(network) => network.check()?,
        None if declared.subnets.iter().any(|subnet| !subnet.routes.is_empty()) => return Err(refuse(&declared.name, "subnet-scoped routes need a provider")),
        None => {}
    }
    Ok(network)
}

fn refuse(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }

// --- [COMPOSITION] ---------------------------------------------------------------------

mod cloud;
pub mod connectivity;
mod digitalocean;
mod forwarding;
mod peering;
mod provider_network;
mod routes;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Policies {
    pub peerings: BTreeMap<Name, Option<Peering>>,
    pub nat: BTreeMap<IpNet, Option<NatGateway>>,
}

impl Policies {
    const fn empty(&self) -> bool { self.peerings.is_empty() && self.nat.is_empty() }
}
pub(crate) async fn reconcile_routes(
    (backend, environment): (&Name, &Environment),
    accounts: &Accounts,
    planned: &BTreeMap<Name, Network>,
    attachments: &BTreeMap<Name, NetworkAttachment>,
    connections: &BTreeMap<Name, zirbana_ssh::Client>,
    (revision, deadline): (Revision, Instant),
    claim: &mut Claim<'_>,
) -> Result<(), DeploymentError> {
    forwarding::reconcile(backend, environment, connections, attachments, revision, claim).await?;
    let digitalocean = routes::reconcile_routes(environment, accounts, planned, attachments, revision, claim).await;
    let checked = match digitalocean {
        Err(error @ DeploymentError::Store(_)) => return Err(error),
        checked => checked,
    };
    let other = Box::pin(cloud::reconcile_cloud_routes(backend, environment, accounts, planned, attachments, revision, claim)).await;
    match (checked, other) {
        (_, Err(error @ DeploymentError::Store(_))) => Err(error),
        (Ok(()), result) | (result, Ok(())) => result,
        (Err(primary), Err(other)) => Err(DeploymentError::Networks(nev![(environment.id.name().clone(), primary), (environment.id.name().clone(), other)])),
    }?;
    peering::retire_obsolete(backend, environment, accounts, revision, claim, deadline).await
}
