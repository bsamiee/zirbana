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
use zirbana::names::Name;
use zirbana::network::vpc::VirtualNetwork;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::unit::Revision;
use zirbana_vendors::VendorsError;
use zirbana_vendors::account::{Accounts, Provider};
use zirbana_vendors::compute::lifecycle::Completion;
use zirbana_vendors::network::{Attachment, Instance, Outcome, Receipt, Route, RouteTable, Scope};

use crate::DeploymentError;

// --- [OBSERVATIONS] --------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Network {
    pub provider: Option<Provider>,
    pub instance: Option<Instance>,
    pub subnets: BTreeMap<IpNet, Option<Instance>>,
    pub routes: BTreeMap<IpNet, BTreeSet<Route>>,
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
                let vpc = request(accounts, declared, &name)?;
                let instance = match &vpc {
                    Some(vpc) => vpc.observe().await?,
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
                            let observed = target.observe().await?;
                            match observed.as_ref() {
                                Some(observed) if observed.ready => match target.cloud_routes(observed) {
                                    Some(cloud) => {
                                        cloud_routes.insert(subnet.cidr, cloud.observe().await?);
                                    }
                                    None if !subnet.routes.is_empty() || subnet.nat.is_some() || !removed.is_empty() => {
                                        routes.insert(subnet.cidr, target.routes(observed)?.observe().await?);
                                    }
                                    None => (),
                                },
                                _ => (),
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
                Ok(Network { provider: vpc.as_ref().map(Scope::provider), instance, subnets, routes, retirements, cloud_routes, policies })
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
) -> Result<(BTreeMap<Name, Attachment>, BTreeSet<(Name, Name)>), DeploymentError> {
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
            let Some(vpc) = request(accounts, declared, &owner)? else { return Ok(()) };
            let snapshot = observed.get(&declared.name).ok_or_else(|| refuse(&declared.name, "no provider observation was recorded"))?;
            let target = OperationTarget::VirtualNetwork(declared.name.clone());
            let instance = Resource { network: &declared.name, revision, target }
                .instance(
                    (snapshot.instance.clone(), vpc.existing().is_some()),
                    vpc.provider(),
                    |instance| vpc.matches(instance),
                    (async |attempt| vpc.create(attempt).await, async |receipt| vpc.status(receipt).await, async || vpc.observe().await),
                    claim,
                    deadline,
                )
                .await?;
            let mut refusals = Vec::new();
            for subnet in &declared.subnets {
                let requested = vpc.subnet(&instance, subnet);
                let child = OperationTarget::Subnet { network: declared.name.clone(), subnet: subnet.cidr };
                let current = match (snapshot.subnets.get(&subnet.cidr).and_then(Clone::clone), snapshot.instance.as_ref().is_some_and(|parent| parent.ready)) {
                    (None, false) if requested.observed_only() => requested.observe().await?,
                    (current, _) => current,
                };
                let result = Resource { network: &declared.name, revision, target: child }
                    .instance(
                        (current, requested.observed_only()),
                        vpc.provider(),
                        |found| requested.matches(found),
                        (async |attempt| requested.create(attempt).await, async |receipt| requested.status(receipt).await, async || requested.observe().await),
                        claim,
                        deadline,
                    )
                    .await;
                match result {
                    Ok(connected) => attachments.extend(subnet.machines.iter().map(|machine| {
                        (machine.name().clone(), Attachment { provider: vpc.provider(), vpc: instance.id.clone(), subnet: connected.id.clone(), forwarding: gateways.contains(machine.name()) })
                    })),
                    Err(error @ DeploymentError::Store(_)) => return Err(error),
                    Err(error) => refusals.push((declared.name.clone(), error)),
                }
            }
            NEVec::try_from_vec(refusals).map_or(Ok(()), |refusals| Err(DeploymentError::Networks(refusals)))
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

struct Resource<'network> {
    network: &'network Name,
    revision: Revision,
    target: OperationTarget,
}

impl Resource<'_> {
    fn operation(&self, action: OperationAction) -> OperationId { OperationId { revision: self.revision, target: self.target.clone(), action } }

    async fn instance(
        &self,
        (observed, adopted): (Option<Instance>, bool),
        provider: Provider,
        matches: impl Fn(&Instance) -> bool,
        (create, status, observe): (
            impl AsyncFnOnce(Uuid) -> Result<Outcome<Instance>, VendorsError>,
            impl AsyncFn(&Receipt) -> Result<Completion, VendorsError>,
            impl AsyncFn() -> Result<Option<Instance>, VendorsError>,
        ),
        claim: &mut Claim<'_>,
        deadline: Instant,
    ) -> Result<Instance, DeploymentError> {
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
                    |instance: &Instance| instance.identity.clone(),
                    (create, async |receipt: &Receipt| if check_pending { status(receipt).await } else { Ok(Completion::Finished) }),
                    claim,
                )
                .await?;
            let instance = match outcome {
                Outcome::Ready(instance) => instance,
                Outcome::Pending { receipt, .. } => self.wait(&status, &observe, Some(&receipt), None).await?,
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
        status: impl AsyncFn(&Receipt) -> Result<Completion, VendorsError>,
        observe: impl AsyncFn() -> Result<Option<Instance>, VendorsError>,
        mut pending: Option<&Receipt>,
        identity: Option<&str>,
    ) -> Result<Instance, DeploymentError> {
        use backon::{BackoffBuilder, ExponentialBuilder};
        let mut delays = ExponentialBuilder::default().with_jitter().without_max_times().build();
        loop {
            let expired = match pending {
                Some(receipt) => match status(receipt).await? {
                    Completion::Pending => None,
                    Completion::Finished => {
                        pending = None;
                        Some(None)
                    }
                    Completion::Expired => {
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
        (create, status): (impl AsyncFnOnce(Uuid) -> Result<Outcome<T>, VendorsError>, impl AsyncFnOnce(&Receipt) -> Result<Completion, VendorsError>),
        claim: &mut Claim<'_>,
    ) -> Result<(OperationId, T), DeploymentError> {
        match self.acquire_step(observed, adopted, provider, identity, (create, status), claim).await? {
            (id, Outcome::Ready(value)) => Ok((id, value)),
            (_, Outcome::Pending { resource, receipt }) => Err(refuse(self.network, format!("{} is awaiting provider operation {receipt} for {resource}", self.target))),
        }
    }

    async fn acquire_step<T>(
        &self,
        observed: Option<T>,
        adopted: bool,
        provider: Provider,
        identity: impl Fn(&T) -> String,
        (create, status): (impl AsyncFnOnce(Uuid) -> Result<Outcome<T>, VendorsError>, impl AsyncFnOnce(&Receipt) -> Result<Completion, VendorsError>),
        claim: &mut Claim<'_>,
    ) -> Result<(OperationId, Outcome<T>), DeploymentError> {
        let action = if adopted { OperationAction::Adopt } else { OperationAction::Create };
        let prior = latest(claim.state(), &self.target);
        if let Some((_, held)) = prior
            && held.outcome().is_none()
            && let Some((locator, receipt)) = provider_operation(held)?
            && status(&receipt).await? == Completion::Pending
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
    if let Outcome::Pending { resource, receipt } = &outcome {
        claim.receive(id, NativeReceipt::ProviderOperation { locator: resource.clone(), operation: serde_json::to_value(receipt)? }).await?;
    }
    Ok(outcome)
}

async fn completed<T>(claim: &mut Claim<'_>, id: &OperationId, network: &Name, outcome: Outcome<T>) -> Result<T, DeploymentError> {
    match pending_outcome(claim, id, outcome).await? {
        Outcome::Ready(value) => Ok(value),
        Outcome::Pending { resource, receipt } => Err(refuse(network, format!("{} is awaiting provider operation {receipt} for {resource}", id.target))),
    }
}

fn provider_operation(held: &Operation) -> Result<Option<(&str, Receipt)>, DeploymentError> {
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
    connection: Option<&zirbana_ssh::connection::Connection>,
) -> Result<bool, DeploymentError> {
    let (name, prefix) = match &operation.target {
        OperationTarget::VirtualNetwork(name) => (name, None),
        OperationTarget::Subnet { network, subnet } => (network, Some(subnet)),
        OperationTarget::SubnetRoute { network, subnet, destination } => match environment.networks.iter().find(|declared| declared.name == *network).and_then(|declared| declared.provider.as_ref()) {
            Some(zirbana::network::vpc::NetworkProvider::Digitalocean { .. }) => return routes::repair(environment, accounts, claim, operation, network, *subnet, *destination).await,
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
        Some((identity, receipt)) => Some((identity, serde_path_to_error::deserialize::<_, Instance>(receipt)?)),
        None if pending.is_some() => None,
        None => return Ok(false),
    };
    let declared = environment.networks.iter().find(|network| network.name == *name).ok_or_else(|| refuse(name, "the operation's declared network is missing"))?;
    let owner = ownership(backend, environment, declared);
    let Some(vpc) = request(accounts, declared, &owner)? else { return Ok(false) };
    if let (None, Some((_, receipt))) = (prefix, &pending)
        && vpc.status(receipt).await? == Completion::Pending
    {
        return Ok(false);
    }
    let Some(network) = vpc.observe().await?.filter(|observed| observed.ready && vpc.matches(observed)) else { return Ok(false) };
    let observed = match prefix {
        None => network,
        Some(prefix) => {
            let subnet = declared.subnets.iter().find(|subnet| subnet.cidr == *prefix).ok_or_else(|| refuse(name, format!("the operation's subnet {prefix} is missing")))?;
            let segment = vpc.subnet(&network, subnet);
            if let Some((_, receipt)) = &pending
                && segment.status(receipt).await? == Completion::Pending
            {
                return Ok(false);
            }
            let Some(observed) = segment.observe().await?.filter(|observed| observed.ready && segment.matches(observed)) else { return Ok(false) };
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

fn ownership(backend: &Name, environment: &Environment, network: &VirtualNetwork) -> String { label(format_args!("{backend}/{}/{}", environment.id.name(), network.name)) }

fn label(identity: fmt::Arguments<'_>) -> String {
    let digest = Hash::hash(identity.to_string().as_bytes());
    format!("n-{}", hex::encode(&digest[..12]))
}

fn request<'declaration>(accounts: &Accounts, declared: &'declaration VirtualNetwork, owner: &'declaration str) -> Result<Option<Scope<'declaration>>, DeploymentError> {
    let vpc = Scope::new(accounts, declared, owner);
    vpc.as_ref().is_none_or(Scope::supports_creation).ok_or_else(|| refuse(&declared.name, "the provider cannot create the requested address ranges"))?;
    let provider = vpc.as_ref().map(Scope::provider);
    for route in declared.subnets.iter().flat_map(|subnet| &subnet.routes) {
        match provider {
            Some(Provider::Digitalocean) if matches!(route.to, IpNet::V4(_)) => (),
            Some(Provider::Aws | Provider::Azure | Provider::Google) => (),
            _ => return Err(refuse(&declared.name, format!("the provider cannot reconcile subnet-scoped route {}", route.to))),
        }
    }
    Ok(vpc)
}

fn refuse(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }

// --- [COMPOSITION] ---------------------------------------------------------------------

mod cloud;
pub mod connectivity;
mod digitalocean;
mod forwarding;
mod peering;
mod routes;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Policies {
    pub peerings: BTreeMap<Name, Option<zirbana_vendors::network::PeeringConnection>>,
    pub nat: BTreeMap<IpNet, Option<zirbana_vendors::network::digitalocean::NatGateway>>,
}

impl Policies {
    const fn empty(&self) -> bool { self.peerings.is_empty() && self.nat.is_empty() }
}
pub(crate) async fn reconcile_routes(
    (backend, environment): (&Name, &Environment),
    accounts: &Accounts,
    planned: &BTreeMap<Name, Network>,
    attachments: &BTreeMap<Name, Attachment>,
    connections: &BTreeMap<Name, zirbana_ssh::connection::Connection>,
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
