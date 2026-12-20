use std::collections::{BTreeMap, BTreeSet};

use backon::{BackoffBuilder, ExponentialBuilder};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use tokio::time::{Instant, sleep, timeout_at};
use zirbana_document::environment::Environment;
use zirbana_document::names::Name;
use zirbana_document::network::vpc::VirtualNetwork;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_state::unit::Revision;
use zirbana_vendors::account::{Accounts, Provider};
use zirbana_vendors::compute::lifecycle::Completion;
use zirbana_vendors::network::digitalocean::PeeringState;
use zirbana_vendors::network::{Instance, NextHop, Outcome, Peering, PeeringConnection, PeeringStatus};

use super::{ownership, provider_operation, refuse, request, retained};
use crate::DeploymentError;

// --- [OBSERVATION] ---------------------------------------------------------------------

pub(super) async fn observe(
    backend: &Name,
    environment: &Environment,
    accounts: &Accounts,
    local: &VirtualNetwork,
    actual: Option<&Instance>,
    state: Option<&Snapshot>,
) -> Result<BTreeMap<Name, Option<PeeringConnection>>, DeploymentError> {
    let mut observed = BTreeMap::new();
    for name in &local.peers {
        let remote = declared(environment, name)?;
        let (left, right) = ordered(local, remote);
        let left_owner = ownership(backend, environment, left);
        let right_owner = ownership(backend, environment, right);
        let (left_scope, right_scope) = scopes(accounts, (left, right), (&left_owner, &right_owner))?;
        let other = if left.name == local.name { &right_scope } else { &left_scope };
        let current = match actual.filter(|current| current.ready) {
            Some(actual) => match other.observe().await?.filter(|observed| observed.ready && other.matches(observed)) {
                Some(available) => {
                    let (first, second) = if left.name == local.name { (actual, &available) } else { (&available, actual) };
                    let peering = Peering::new((&left_scope, first), (&right_scope, second))?;
                    let history = state.map(|state| recorded(state, &target(left, right), &left.name, left_scope.provider())).transpose()?.flatten();
                    let peering = match &history {
                        Some(held) => peering.with_recorded_identity(held),
                        None => peering,
                    };
                    peering.observe().await?
                }
                None => None,
            },
            None => None,
        };
        observed.insert(name.clone(), current);
    }
    Ok(observed)
}

fn target(left: &VirtualNetwork, right: &VirtualNetwork) -> OperationTarget {
    OperationTarget::Peering { network: left.name.clone(), peer: right.name.clone() }
}

fn ordered<'definition>(left: &'definition VirtualNetwork, right: &'definition VirtualNetwork) -> (&'definition VirtualNetwork, &'definition VirtualNetwork) {
    if left.name <= right.name { (left, right) } else { (right, left) }
}

fn declared<'definition>(environment: &'definition Environment, name: &Name) -> Result<&'definition VirtualNetwork, DeploymentError> {
    environment.networks.iter().find(|network| network.name == *name).ok_or_else(|| refuse(name, "the declared peering endpoint is absent"))
}

fn scopes<'scope>(
    accounts: &Accounts,
    (left, right): (&'scope VirtualNetwork, &'scope VirtualNetwork),
    (left_owner, right_owner): (&'scope str, &'scope str),
) -> Result<(zirbana_vendors::network::Scope<'scope>, zirbana_vendors::network::Scope<'scope>), DeploymentError> {
    let pair = request(accounts, left, left_owner)?.zip(request(accounts, right, right_owner)?);
    pair.filter(|(left, right)| left.provider() == right.provider()).ok_or_else(|| refuse(&left.name, "native peering requires two networks on the same provider"))
}

fn allocated(state: &Snapshot, name: &Name) -> Result<Instance, DeploymentError> {
    retained::<Instance>(state, &OperationTarget::VirtualNetwork(name.clone()))?
        .filter(|instance| instance.ready)
        .ok_or_else(|| refuse(name, "the peering endpoint has no ready network receipt"))
}

pub(super) fn routes(environment: &Environment, local: &VirtualNetwork, state: &Snapshot) -> Result<BTreeMap<ipnet::IpNet, NextHop>, DeploymentError> {
    let mut routes = BTreeMap::new();
    for remote in environment.networks.iter().filter(|remote| local.peers.contains(&remote.name) || remote.peers.contains(&local.name)) {
        let (left, right) = ordered(local, remote);
        let target = target(left, right);
        let native = recorded(state, &target, &local.name, Provider::Aws)?
            .filter(|native| native.state == PeeringStatus::Active)
            .and_then(|native| native.identities.into_iter().next())
            .ok_or_else(|| refuse(&local.name, format!("{target} has no active native receipt")))?;
        for prefix in remote.subnets.iter().filter(|subnet| !subnet.machines.is_empty()).map(|subnet| subnet.cidr) {
            routes.insert(prefix, NextHop::Peering(native.clone())).is_none().ok_or_else(|| refuse(&local.name, format!("multiple peers claim the route to {prefix}")))?;
        }
    }
    Ok(routes)
}

fn recorded(state: &Snapshot, target: &OperationTarget, network: &Name, provider: Provider) -> Result<Option<PeeringConnection>, DeploymentError> {
    state.journal().latest_where(target, |id, _| id.action == OperationAction::Create)
        .and_then(|(_, operation)| operation.receipts().iter().rev().find(|receipt| matches!(receipt, NativeReceipt::ProviderAllocation { .. })))
        .map(|receipt| match receipt {
            NativeReceipt::ProviderAllocation { receipt, .. } if provider == Provider::Digitalocean && receipt.get("id").is_some() => {
                let found: zirbana_vendors::network::digitalocean::Peering = serde::Deserialize::deserialize(receipt)?;
                Ok(PeeringConnection { identities: vec![found.id.to_string()], state: match found.state {
                    PeeringState::Active => PeeringStatus::Active,
                    PeeringState::Provisioning => PeeringStatus::Provisioning,
                    PeeringState::Deleting => PeeringStatus::Retiring,
                    PeeringState::Unknown => PeeringStatus::Unknown,
                } })
            }
            receipt => receipt.provider_data().map_err(DeploymentError::from)?.map(|(_, found)| found).ok_or_else(|| refuse(network, "the native peering receipt has no allocation")),
        })
        .transpose()
}

// --- [CONVERGENCE] ---------------------------------------------------------------------

pub(super) async fn reconcile(backend: &Name, environment: &Environment, accounts: &Accounts, revision: Revision, claim: &mut Claim<'_>, deadline: Instant) -> Result<BTreeSet<(Name, Name)>, DeploymentError> {
    let mut failures = Vec::new();
    let mut active = BTreeSet::new();
    for local in &environment.networks {
        for remote in &local.peers {
            let result = async {
                let (left, right) = ordered(local, declared(environment, remote)?);
                let target = target(left, right);
                let id = claim.state().journal().latest(&target).filter(|(id, _)| id.action == OperationAction::Create).map_or_else(
                    || OperationId { revision, target: target.clone(), action: OperationAction::Create },
                    |(id, _)| id.clone(),
                );
                converge(backend, environment, accounts, claim, &id, deadline, true).await?.ok_or_else(|| refuse(&left.name, format!("{} is pending", id.target)))?;
                Ok::<_, DeploymentError>((left.name.clone(), right.name.clone()))
            }.await;
            match result {
                Ok(pair) => { active.insert(pair); }
                Err(error @ DeploymentError::Store(_)) => return Err(error),
                Err(error) => failures.push((local.name.clone(), error)),
            }
        }
    }
    NEVec::try_from_vec(failures).map_or(Ok(active), |errors| Err(DeploymentError::Networks(errors)))
}

pub(super) async fn repair(backend: &Name, environment: &Environment, accounts: &Accounts, claim: &mut Claim<'_>, id: &OperationId) -> Result<bool, DeploymentError> {
    match claim.state().journal().get(id).filter(|operation| operation.outcome().is_none()) {
        Some(_) => converge(backend, environment, accounts, claim, id, Instant::now(), false).await.map(|outcome| outcome.is_some()),
        None => Ok(false),
    }
}

pub(super) async fn retire_obsolete(backend: &Name, environment: &Environment, accounts: &Accounts, revision: Revision, claim: &mut Claim<'_>, deadline: Instant) -> Result<(), DeploymentError> {
    let leave = environment.networks.iter().flat_map(|network| network.peers.iter().filter_map(|peer| {
        let remote = environment.networks.iter().find(|remote| &remote.name == peer)?;
        let (left, right) = ordered(network, remote);
        Some((left.name.clone(), right.name.clone()))
    })).collect::<BTreeSet<_>>();
    let mut retiring = BTreeSet::new();
    for (id, _) in claim.state().journal().iter() {
        let OperationTarget::Peering { network, peer } = &id.target else { continue };
        let declared = |name| environment.networks.iter().any(|network| &network.name == name);
        if declared(network) && declared(peer) && !leave.contains(&(network.clone(), peer.clone())) {
            retiring.insert((network.clone(), peer.clone()));
        }
    }
    let mut failures = Vec::new();
    for (network, peer) in retiring {
        let target = OperationTarget::Peering { network: network.clone(), peer };
        let Some((previous, found)) = claim.state().journal().latest(&target) else { continue };
        let id = match (previous.action, found.outcome()) {
            (OperationAction::Retire, Some(OperationOutcome::Applied)) => continue,
            (OperationAction::Retire, _) => previous.clone(),
            (OperationAction::Create, Some(OperationOutcome::Applied)) => OperationId { revision, target: target.clone(), action: OperationAction::Retire },
            _ => continue,
        };
        let removed = converge(backend, environment, accounts, claim, &id, deadline, true).await
            .and_then(|settled| settled.ok_or_else(|| refuse(&network, format!("{target} is still retiring"))));
        match removed {
            Ok(()) => (),
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(error) => failures.push((network, error)),
        }
    }
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Networks(failures)))
}

async fn converge(backend: &Name, environment: &Environment, accounts: &Accounts, claim: &mut Claim<'_>, id: &OperationId, deadline: Instant, mutate: bool) -> Result<Option<()>, DeploymentError> {
    let (network, peer) = match &id.target {
        OperationTarget::Peering { network, peer } => (network, peer),
        _ => return Err(refuse(environment.id.name(), format!("{} is not a peering", id.target))),
    };
    let (left, right) = (declared(environment, network)?, declared(environment, peer)?);
    let (left_owner, right_owner) = (ownership(backend, environment, left), ownership(backend, environment, right));
    let (left_scope, right_scope) = scopes(accounts, (left, right), (&left_owner, &right_owner))?;
    let (first, second) = (allocated(claim.state(), network)?, allocated(claim.state(), peer)?);
    let provider = left_scope.provider();
    let history = recorded(claim.state(), &id.target, network, provider)?;
    let peering = Peering::new((&left_scope, &first), (&right_scope, &second))?;
    let peering = match &history {
        Some(held) => peering.with_recorded_identity(held),
        None => peering,
    };
    let retire = id.action == OperationAction::Retire;
    let phase = claim.state().journal().get(id);
    let mut intended = phase.is_some();
    let mut pending = phase.map(provider_operation).transpose()?.flatten().map(|(_, receipt)| receipt);
    let settled = match phase.and_then(Operation::outcome) {
        Some(OperationOutcome::Applied) if retire => return Ok(Some(())),
        Some(OperationOutcome::Applied) => true,
        Some(OperationOutcome::Rejected { reason }) => return Err(refuse(network, reason)),
        None => false,
    };
    let mut delays = ExponentialBuilder::default().with_jitter().without_max_times().build();
    let within = async {
        loop {
            let waiting = match pending.as_ref() {
                Some(receipt) => peering.status(receipt).await? == Completion::Pending,
                None => false,
            };
            if !waiting {
                match peering.observe().await? {
                    None if retire => {
                        if mutate {
                            claim.intend(id, Timestamp::now(), None).await?;
                        }
                        claim.complete(id, NativeReceipt::Removed, Timestamp::now()).await?;
                        return Ok(Some(()));
                    }
                    Some(observed) if !retire && observed.state == PeeringStatus::Active => {
                        intended.ok_or_else(|| refuse(network, format!("{} exists without a recorded owner", id.target)))?;
                        if let Some(held) = &history {
                            (held.identities == observed.identities).ok_or_else(|| refuse(network, format!("{} has a different native identity", id.target)))?;
                        }
                        if !settled {
                            claim.complete(id, evidence(network, &observed)?, Timestamp::now()).await?;
                        }
                        return Ok(Some(()));
                    }
                    _ if !mutate => return Ok(None),
                    Some(_) if retire => {
                        let expected = history.as_ref().ok_or_else(|| refuse(network, format!("{} has no recorded native identity to retire", id.target)))?;
                        let request = claim.intend(id, Timestamp::now(), None).await?;
                        pending = peering.retire(expected, request).await?;
                        if let Some(receipt) = &pending {
                            announce(claim, id, id.target.to_string(), receipt).await?;
                        }
                    }
                    None if intended && pending.is_none() && matches!(provider, Provider::Aws | Provider::Digitalocean) => {
                        return Err(refuse(network, format!("the earlier request for {} has no provider outcome", id.target)));
                    }
                    Some(_) if !intended => return Err(refuse(network, format!("{} exists without a recorded owner", id.target))),
                    _ => {
                        let request = claim.intend(id, Timestamp::now(), None).await?;
                        intended = true;
                        pending = match peering.connect(request).await? {
                            Outcome::Pending { resource, receipt } => {
                                announce(claim, id, resource, &receipt).await?;
                                Some(receipt)
                            }
                            Outcome::Ready(observed) => {
                                if matches!(provider, Provider::Aws | Provider::Digitalocean) {
                                    claim.receive(id, evidence(network, &observed)?).await?;
                                }
                                None
                            }
                        };
                    }
                }
            }
            match (mutate, delays.next()) {
                (true, Some(delay)) => sleep(delay).await,
                _ => return Ok(None),
            }
        }
    };
    if mutate { timeout_at(deadline, within).await.map_err(|_| refuse(network, format!("{} did not settle before the deadline", id.target)))? } else { within.await }
}

fn evidence(network: &Name, observed: &PeeringConnection) -> Result<NativeReceipt, DeploymentError> {
    let identity = observed.identities.first().ok_or_else(|| refuse(network, "the peering has no native identity"))?;
    Ok(NativeReceipt::ProviderAllocation { identity: identity.clone(), receipt: serde_json::to_value(observed)? })
}

async fn announce(claim: &mut Claim<'_>, id: &OperationId, locator: String, receipt: &zirbana_vendors::network::Receipt) -> Result<(), DeploymentError> {
    Ok(claim.receive(id, NativeReceipt::ProviderOperation { locator, operation: serde_json::to_value(receipt)? }).await?)
}
