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
use uuid::Uuid;
use zirbana_document::environment::Environment;
use zirbana_document::names::Name;
use zirbana_document::network::VirtualNetwork;
use zirbana_state::bucket::Revision;
use zirbana_state::environment::{EnvironmentLock, EnvironmentState};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::account::{Accounts, Provider};
use zirbana_vendors::network::{Attachment, Instance, NetworkScope, Route, RouteTable};

use crate::error::DeploymentError;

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

pub(crate) async fn observe(
    backend: &Name,
    environment: &Environment,
    accounts: &Accounts<'_>,
    state: Option<&EnvironmentState>,
    bound: NonZero<usize>,
) -> BTreeMap<Name, Result<Network, DeploymentError>> {
    let tracked = state.into_iter().flat_map(routes::tracked).map(|(network, subnet, destination)| ((network, subnet), destination)).into_group_map();
    stream::iter(&environment.networks)
        .map(async |declared| {
            let name = ownership(backend, environment, declared);
            let observed = async {
                let vpc = request(accounts, declared, &name)?;
                let policies = digitalocean::observe(backend, environment, declared, accounts).await?;
                let instance = match &vpc {
                    Some(vpc) => vpc.observe().await?,
                    None => None,
                };
                let mut subnets = BTreeMap::new();
                let mut routes = BTreeMap::new();
                let mut cloud_routes = BTreeMap::new();
                let mut retirements = BTreeMap::new();
                for subnet in &declared.subnets {
                    let removed = tracked
                        .get(&(&declared.name, subnet.cidr))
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
                Ok(Network { provider: vpc.as_ref().map(NetworkScope::provider), instance, subnets, routes, retirements, cloud_routes, policies })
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
    accounts: &Accounts<'_>,
    planned: &BTreeMap<Name, Network>,
    revision: Revision,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
    bound: NonZero<usize>,
) -> Result<BTreeMap<Name, Attachment>, DeploymentError> {
    let observed = observe(backend, environment, accounts, Some(state), bound)
        .await
        .into_iter()
        .map(|(name, observed)| {
            let observed = observed?;
            (planned.get(&name) == Some(&observed)).ok_or_else(|| refuse(&name, "the provider's network or subnet observations changed after planning"))?;
            Ok((name, observed))
        })
        .collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
    let gateways = environment.networks.iter().flat_map(|network| &network.subnets).flat_map(|subnet| &subnet.routes).map(|route| route.via.name()).collect::<BTreeSet<_>>();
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
            let planned = observed.get(&declared.name).ok_or_else(|| refuse(&declared.name, "no provider observation was recorded"))?;
            let target = OperationTarget::VirtualNetwork(declared.name.clone());
            let instance = Resource { network: &declared.name, revision, target }
                .instance(planned.instance.clone(), vpc.existing().is_some(), vpc.provider(), |instance| vpc.matches(instance), async |attempt| vpc.create(attempt).await, state, lock)
                .await?;
            let mut failures = Vec::new();
            for subnet in &declared.subnets {
                let requested = vpc.subnet(&instance, subnet);
                let target = OperationTarget::Subnet { network: declared.name.clone(), subnet: subnet.cidr };
                let current = planned.subnets.get(&subnet.cidr).and_then(Clone::clone);
                let result = Resource { network: &declared.name, revision, target }
                    .instance(current, requested.observed_only(), vpc.provider(), |instance| requested.matches(instance), async |attempt| requested.create(attempt).await, state, lock)
                    .await;
                match result {
                    Ok(connected) => attachments.extend(subnet.machines.iter().map(|machine| {
                        (machine.name().clone(), Attachment { provider: vpc.provider(), vpc: instance.id.clone(), subnet: connected.id.clone(), forwarding: gateways.contains(machine.name()) })
                    })),
                    Err(error @ DeploymentError::Store(_)) => return Err(error),
                    Err(error) => failures.push((declared.name.clone(), error)),
                }
            }
            NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Networks(failures)))
        }
        .await;
        match result {
            Ok(()) => (),
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(error) => failures.push((declared.name.clone(), error)),
        }
    }
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Networks(failures)))?;
    digitalocean::reconcile(backend, environment, accounts, &observed, revision, state, lock).await?;
    Ok(attachments)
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
        observed: Option<Instance>,
        adopted: bool,
        provider: Provider,
        matches: impl FnOnce(&Instance) -> bool,
        create: impl AsyncFnOnce(Uuid) -> Result<Instance, zirbana_vendors::network::Error>,
        state: &mut EnvironmentState,
        lock: &mut EnvironmentLock<'_>,
    ) -> Result<Instance, DeploymentError> {
        let (id, instance) = self.acquire(observed, adopted, provider == Provider::Google, |instance| instance.identity.clone(), create, state, lock).await?;
        self.settle(&id, instance.identity.clone(), &instance, instance.ready && matches(&instance), state, lock).await?;
        Ok(instance)
    }

    async fn acquire<T>(
        &self,
        observed: Option<T>,
        adopted: bool,
        replayable: bool,
        identity: impl FnOnce(&T) -> String,
        create: impl AsyncFnOnce(Uuid) -> Result<T, zirbana_vendors::network::Error>,
        state: &mut EnvironmentState,
        lock: &mut EnvironmentLock<'_>,
    ) -> Result<(OperationId, T), DeploymentError> {
        let action = match adopted {
            true => OperationAction::Adopt,
            false => OperationAction::Create,
        };
        let prior = latest(state, &self.target);
        match (prior, observed) {
            (Some((id, held)), Some(observed)) => {
                let owned = id.action == action || id.action == OperationAction::Resize && state.journal().iter().any(|(earlier, _)| earlier.target == self.target && earlier.action == action);
                owned.ok_or_else(|| self.refuse("has a different ownership mode from state"))?;
                match held.receipts().last() {
                    Some(NativeReceipt::ProviderAllocation { identity: held, .. }) if *held == identity(&observed) => Ok((id.clone(), observed)),
                    None if id.revision == self.revision && held.outcome().is_none() => Ok((id.clone(), observed)),
                    _ => Err(self.refuse("does not identify the recorded native resource")),
                }
            }
            (None, Some(observed)) if adopted => {
                let id = self.operation(action);
                lock.intend(state, &id, Timestamp::now(), None).await?;
                Ok((id, observed))
            }
            (None, Some(_)) => Err(self.refuse("is visible without recorded ownership")),
            (Some((id, held)), None) if replayable && id.revision == self.revision && id.action == action && !adopted && held.outcome().is_none() && held.receipts().is_empty() =>
                Ok((id.clone(), create(held.request()).await?)),
            (Some(_), None) => Err(self.refuse("could not be observed. Resolve the earlier operation before requesting a replacement")),
            (None, None) if adopted => Err(self.refuse("was not found at its declared native identity")),
            (None, None) => {
                let id = self.operation(action);
                let attempt = lock.intend(state, &id, Timestamp::now(), None).await?;
                Ok((id, create(attempt).await?))
            }
        }
    }

    async fn settle(&self, id: &OperationId, identity: String, evidence: &impl Serialize, ready: bool, state: &mut EnvironmentState, lock: &mut EnvironmentLock<'_>) -> Result<(), DeploymentError> {
        let outcome = state.journal().get(id).and_then(Operation::outcome);
        match outcome {
            Some(OperationOutcome::Applied) => ready.ok_or_else(|| self.refuse("has no ready native resource matching the declaration")),
            Some(OperationOutcome::Rejected { reason }) => Err(self.refuse(reason)),
            None => {
                receive(state, lock, id, identity, evidence).await?;
                ready.ok_or_else(|| self.refuse("has no ready native resource matching the declaration"))?;
                Ok(lock.finish(state, id, OperationOutcome::Applied, Timestamp::now()).await?)
            }
        }
    }

    fn refuse(&self, reason: &str) -> DeploymentError { refuse(self.network, format!("{} {reason}", self.target)) }
}

async fn receive(state: &mut EnvironmentState, lock: &mut EnvironmentLock<'_>, id: &OperationId, identity: String, evidence: &impl Serialize) -> Result<(), DeploymentError> {
    Ok(lock.receive(state, id, NativeReceipt::ProviderAllocation { identity, receipt: serde_json::to_value(evidence)? }).await?)
}

pub(crate) async fn repair(
    backend: &Name,
    environment: &Environment,
    accounts: &Accounts<'_>,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
    operation: &OperationId,
) -> Result<bool, DeploymentError> {
    let (name, prefix) = match &operation.target {
        OperationTarget::VirtualNetwork(name) => (name, None),
        OperationTarget::Subnet { network, subnet } => (network, Some(subnet)),
        OperationTarget::SubnetRoute { network, subnet, destination } => match environment.networks.iter().find(|declared| declared.name == *network).and_then(|declared| declared.provider.as_ref()) {
            Some(zirbana_document::network::NetworkProvider::Digitalocean { .. }) => return routes::repair(environment, accounts, state, lock, operation, network, *subnet, *destination).await,
            Some(_) => return cloud::repair(backend, environment, accounts, state, lock, operation).await,
            None => return Ok(false),
        },
        OperationTarget::SubnetRouteTable { .. } | OperationTarget::SubnetRouteAttachment { .. } | OperationTarget::Gateway(_) =>
            return cloud::repair(backend, environment, accounts, state, lock, operation).await,
        OperationTarget::Peering { .. } | OperationTarget::Nat { .. } => return digitalocean::repair(backend, environment, accounts, state, lock, operation).await,
        _ => return Ok(false),
    };
    let Some(held) = state.journal().get(operation).filter(|held| held.outcome().is_none()) else { return Ok(false) };
    let Some(NativeReceipt::ProviderAllocation { identity, receipt }) = held.receipts().last() else { return Ok(false) };
    let prior: Instance = serde_json::from_value(receipt.clone()).map_err(|error| refuse(name, format!("could not read the recorded network resource: {error}")))?;
    let declared = environment.networks.iter().find(|network| network.name == *name).ok_or_else(|| refuse(name, "the operation's declared network is missing"))?;
    let owner = ownership(backend, environment, declared);
    let Some(vpc) = request(accounts, declared, &owner)? else { return Ok(false) };
    let Some(network) = vpc.observe().await?.filter(|observed| observed.ready && vpc.matches(observed)) else { return Ok(false) };
    let observed = match prefix {
        None => network,
        Some(prefix) => {
            let subnet = declared.subnets.iter().find(|subnet| subnet.cidr == *prefix).ok_or_else(|| refuse(name, format!("the operation's subnet {prefix} is missing")))?;
            let segment = vpc.subnet(&network, subnet);
            let Some(observed) = segment.observe().await?.filter(|observed| observed.ready && segment.matches(observed)) else { return Ok(false) };
            observed
        }
    };
    match *identity == observed.identity && prior.id == observed.id && prior.prefixes == observed.prefixes {
        true => {
            receive(state, lock, operation, observed.identity.clone(), &observed).await?;
            lock.finish(state, operation, OperationOutcome::Applied, Timestamp::now()).await?;
            Ok(true)
        }
        false => Err(refuse(name, "the visible resource differs from the recorded provider receipt")),
    }
}

fn latest<'state>(state: &'state EnvironmentState, target: &OperationTarget) -> Option<(&'state OperationId, &'state Operation)> {
    state.journal().iter().filter(|(id, _)| id.target == *target).max_by_key(|(id, operation)| (id.revision.at, operation.at(), id.revision.id))
}

fn retained<T: DeserializeOwned>(state: &EnvironmentState, target: &OperationTarget) -> Result<Option<T>, DeploymentError> {
    match latest(state, target).and_then(|(_, operation)| operation.receipts().last()) {
        Some(NativeReceipt::ProviderAllocation { receipt, .. }) => serde_json::from_value(receipt.clone()).map(Some).map_err(DeploymentError::from),
        _ => Ok(None),
    }
}

// --- [IDENTITY] ------------------------------------------------------------------------

fn ownership(backend: &Name, environment: &Environment, network: &VirtualNetwork) -> String { label(format_args!("{backend}/{}/{}", environment.id.name(), network.name)) }

fn label(identity: fmt::Arguments<'_>) -> String {
    let digest = Hash::hash(identity.to_string().as_bytes());
    format!("n-{}", hex::encode(&digest[..12]))
}

fn request<'declaration, 'secrets>(
    accounts: &Accounts<'secrets>,
    declared: &'declaration VirtualNetwork,
    owner: &'declaration str,
) -> Result<Option<NetworkScope<'declaration, 'secrets>>, DeploymentError> {
    let vpc = NetworkScope::new(accounts, declared, owner);
    vpc.as_ref().is_none_or(NetworkScope::supports_creation).ok_or_else(|| refuse(&declared.name, "the provider cannot create the requested address ranges"))?;
    let provider = vpc.as_ref().map(NetworkScope::provider);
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
mod routes;

pub use digitalocean::Policies;
pub(crate) async fn reconcile_routes(
    backend: &Name,
    environment: &Environment,
    accounts: &Accounts<'_>,
    planned: &BTreeMap<Name, Network>,
    attachments: &BTreeMap<Name, Attachment>,
    connections: &BTreeMap<Name, zirbana_ssh::connection::Connection>,
    revision: Revision,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<(), DeploymentError> {
    forwarding::reconcile(backend, environment, connections, attachments, revision, state, lock).await?;
    let digitalocean = routes::reconcile_routes(environment, accounts, planned, attachments, revision, state, lock).await;
    let checked = match digitalocean {
        Err(error @ DeploymentError::Store(_)) => return Err(error),
        checked => checked,
    };
    let other = cloud::reconcile_cloud_routes(backend, environment, accounts, planned, attachments, revision, state, lock).await;
    match (checked, other) {
        (Ok(()), result) | (result, Ok(())) => result,
        (Err(digitalocean), Err(other)) => Err(DeploymentError::Networks(nev![(environment.id.name().clone(), digitalocean), (environment.id.name().clone(), other)])),
    }
}
