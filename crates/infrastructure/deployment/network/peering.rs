use std::collections::{BTreeMap, BTreeSet};

use backon::{BackoffBuilder, ExponentialBuilder};
use ipnet::IpNet;
use itertools::Itertools;
use jiff::Timestamp;
use tokio::time::{Instant, sleep, timeout_at};
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana_accounts::Progress;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};
use zirbana_virtual_networks::peerings::{Peering, PeeringState, Peerings};
use zirbana_virtual_networks::routes::NextHop;
use zirbana_virtual_networks::{Outcome, networks};

use super::provider_network::ProviderNetwork;
use super::{Topology, allocated, evidence, keep, provider_operation, refuse, settled};
use crate::DeploymentError;
use crate::record::Deployed;

// --- [OBSERVATION] ---------------------------------------------------------------------

pub(super) async fn observe(
    topology: &Topology<'_>,
    local: &ProviderNetwork<'_>,
    actual: Option<&networks::Network>,
    state: Option<&Snapshot<Deployed>>,
) -> Result<BTreeMap<Name, Option<Peering>>, DeploymentError> {
    let mut observed = BTreeMap::new();
    for name in &local.declared.peers {
        let remote = topology.open(topology.declared(name)?).await?.ok_or_else(|| refuse(name, "native peering requires a provider network"))?;
        let available = remote.read().await?.filter(|opposite| opposite.ready && remote.matches(opposite));
        let current = match actual.filter(|current| current.ready).zip(available.as_ref()) {
            Some((actual, available)) => {
                let mut sides = [(local, actual), (&remote, available)];
                sides.sort_by_key(|(side, _)| &side.declared.name);
                let [(left, first), (right, second)] = sides;
                let peering = Peerings::between((&left.networks, first), (&right.networks, second))?;
                let history = state.map(|state| recorded(state, &target(left.declared, right.declared), &left.declared.name)).transpose()?.flatten();
                match &history {
                    Some(held) => peering.with_recorded(held),
                    None => peering,
                }
                .read()
                .await?
            }
            None => None,
        };
        observed.insert(name.clone(), current);
    }
    Ok(observed)
}

fn target(left: &Vpc, right: &Vpc) -> OperationTarget { OperationTarget::Peering { network: left.name.clone(), peer: right.name.clone() } }

fn ordered<'definition>(left: &'definition Vpc, right: &'definition Vpc) -> (&'definition Vpc, &'definition Vpc) { if left.name <= right.name { (left, right) } else { (right, left) } }

pub(super) fn ranges<'environment>(environment: &'environment Environment, local: &'environment Vpc) -> impl Iterator<Item = (&'environment Vpc, IpNet)> {
    let peers = environment.networks.iter().filter(|remote| local.peers.contains(&remote.name) || remote.peers.contains(&local.name));
    peers.flat_map(|remote| remote.subnets.iter().filter(|subnet| !subnet.machines.is_empty()).map(move |subnet| (remote, subnet.cidr)))
}

pub(super) fn routes(environment: &Environment, local: &Vpc, state: &Snapshot<Deployed>) -> Result<BTreeMap<IpNet, NextHop>, DeploymentError> {
    let mut routes = BTreeMap::new();
    for (remote, range) in ranges(environment, local) {
        let (left, right) = ordered(local, remote);
        let target = target(left, right);
        let native = recorded(state, &target, &local.name)?
            .filter(|native| native.state == PeeringState::Active)
            .and_then(|native| native.identities.into_iter().next())
            .ok_or_else(|| refuse(&local.name, format!("{target} has no active native receipt")))?;
        routes.insert(range, NextHop::Peering(native)).is_none().ok_or_else(|| refuse(&local.name, format!("multiple peers claim the route to {range}")))?;
    }
    Ok(routes)
}

fn recorded(state: &Snapshot<Deployed>, target: &OperationTarget, network: &Name) -> Result<Option<Peering>, DeploymentError> {
    if matches!(state.journal().latest(target), Some((id, operation)) if id.action == OperationAction::Retire && operation.outcome() == Some(&OperationOutcome::Applied)) {
        return Ok(None);
    }
    state
        .journal()
        .latest_where(target, |id, _| id.action == OperationAction::Create)
        .and_then(|(_, operation)| operation.receipts().iter().rev().find(|receipt| matches!(receipt, NativeReceipt::ProviderAllocation { .. })))
        .map(|receipt| receipt.provider_data().map_err(DeploymentError::from)?.map(|(_, found)| found).ok_or_else(|| refuse(network, "the native peering receipt has no allocation")))
        .transpose()
}

// --- [CONVERGENCE] ---------------------------------------------------------------------

pub(super) async fn reconcile(topology: &Topology<'_>, revision: Revision, claim: &mut Claim<'_, Deployed>, deadline: Instant) -> Result<BTreeSet<(Name, Name)>, DeploymentError> {
    let mut failures = Vec::new();
    let mut active = BTreeSet::new();
    for local in &topology.environment.networks {
        for remote in &local.peers {
            let (left, right) = ordered(local, topology.declared(remote)?);
            let target = target(left, right);
            let prior = claim.state().journal().latest(&target).filter(|(id, _)| id.action == OperationAction::Create).map(|(id, _)| id.clone());
            let id = prior.unwrap_or(OperationId { revision, target, action: OperationAction::Create });
            let converged = converge(topology, claim, &id, deadline, true).await.and_then(|settled| settled.ok_or_else(|| refuse(&left.name, format!("{} is pending", id.target))));
            active.extend(keep(&mut failures, &local.name, converged)?.map(|()| (left.name.clone(), right.name.clone())));
        }
    }
    settled(failures).map(|()| active)
}

pub(super) async fn repair(topology: &Topology<'_>, claim: &mut Claim<'_, Deployed>, id: &OperationId) -> Result<bool, DeploymentError> {
    converge(topology, claim, id, Instant::now(), false).await.map(|outcome| outcome.is_some())
}

pub(super) async fn retire_obsolete(topology: &Topology<'_>, revision: Revision, claim: &mut Claim<'_, Deployed>, deadline: Instant) -> Result<(), DeploymentError> {
    let networks = &topology.environment.networks;
    let declared = |name: &Name| networks.iter().find(|candidate| candidate.name == *name);
    let recorded = claim.state().journal().iter().filter_map(|(id, _)| match &id.target {
        OperationTarget::Peering { network, peer } => {
            let (left, right) = declared(network).zip(declared(peer))?;
            (!left.peers.contains(peer) && !right.peers.contains(network)).then(|| (id.target.clone(), network.clone()))
        }
        _ => None,
    });
    let retiring = recorded.unique_by(|(target, _)| target.to_string()).collect::<Vec<_>>();
    let mut failures = Vec::new();
    for (target, network) in retiring {
        let Some((previous, found)) = claim.state().journal().current(&target) else { continue };
        let id = match (previous.action, found.outcome()) {
            (OperationAction::Retire, _) => Ok(previous.clone()),
            (OperationAction::Create, Some(OperationOutcome::Applied)) => Ok(OperationId { revision, target: target.clone(), action: OperationAction::Retire }),
            (OperationAction::Create, None) => Err(refuse(&network, format!("{target} has an unsettled creation and needs repair"))),
            _ => continue,
        };
        let Some(id) = keep(&mut failures, &network, id)? else { continue };
        let removed = converge(topology, claim, &id, deadline, true).await.and_then(|settled| settled.ok_or_else(|| refuse(&network, format!("{target} is still retiring"))));
        keep(&mut failures, &network, removed)?;
    }
    settled(failures)
}

pub(super) async fn converge(topology: &Topology<'_>, claim: &mut Claim<'_, Deployed>, id: &OperationId, deadline: Instant, mutate: bool) -> Result<Option<()>, DeploymentError> {
    let OperationTarget::Peering { network, peer } = &id.target else {
        return Err(refuse(topology.environment.id.name(), format!("{} is not a peering", id.target)));
    };
    let scopes = topology.open(topology.declared(network)?).await?.zip(topology.open(topology.declared(peer)?).await?);
    let (left, right) = scopes.ok_or_else(|| refuse(network, "native peering requires two provider networks"))?;
    let allocation = |name: &Name| allocated(claim.state(), name, &OperationTarget::VirtualNetwork(name.clone()));
    let (first, second) = (allocation(network)?, allocation(peer)?);
    let mut history = recorded(claim.state(), &id.target, network)?;
    let peering = Peerings::between((&left.networks, &first), (&right.networks, &second))?;
    let mut peering = match &history {
        Some(held) => peering.with_recorded(held),
        None => peering,
    };
    let repeats = peering.repeats_creation();
    let retire = id.action == OperationAction::Retire;
    let phase = claim.state().journal().get(id);
    let mut intended = phase.is_some();
    let mut requested = false;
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
            let expired = match pending.as_ref() {
                Some(receipt) => match peering.status(receipt).await? {
                    Progress::Pending => None,
                    Progress::Finished => {
                        pending = None;
                        Some(None)
                    }
                    Progress::Expired => Some(pending.take()),
                },
                None => Some(None),
            };
            if let Some(expired) = expired {
                match peering.read().await? {
                    None if retire => {
                        if mutate {
                            claim.intend(id, Timestamp::now(), None).await?;
                        }
                        claim.complete(id, NativeReceipt::Removed, Timestamp::now()).await?;
                        return Ok(Some(()));
                    }
                    Some(observed) if !retire && observed.state == PeeringState::Active => {
                        intended.ok_or_else(|| refuse(network, format!("{} exists without a recorded owner", id.target)))?;
                        if history.is_some() {
                            peering.matches_recorded(&observed).ok_or_else(|| refuse(network, format!("{} has a different native identity", id.target)))?;
                        }
                        if !settled {
                            claim.complete(id, receipt(network, &observed)?, Timestamp::now()).await?;
                        }
                        return Ok(Some(()));
                    }
                    _ if !mutate => return Ok(None),
                    None if settled => return Err(refuse(network, format!("{} is missing after its recorded creation", id.target))),
                    Some(_) if settled => return Err(refuse(network, format!("{} is no longer active", id.target))),
                    Some(_) if retire => {
                        let expected = history.as_ref().ok_or_else(|| refuse(network, format!("{} has no recorded native identity to retire", id.target)))?;
                        let request = claim.intend(id, Timestamp::now(), None).await?;
                        pending = peering.delete(expected, request).await?;
                        if let Some(receipt) = &pending {
                            announce(claim, id, id.target.to_string(), receipt).await?;
                        }
                    }
                    None if let Some(receipt) = &expired => {
                        return Err(refuse(network, format!("{} could not be observed after provider operation {receipt} expired", id.target)));
                    }
                    None if requested && !repeats => (),
                    Some(_) if !intended => return Err(refuse(network, format!("{} exists without a recorded owner", id.target))),
                    Some(observed) if matches!(observed.state, PeeringState::Deleting | PeeringState::Unknown) => {
                        return Err(refuse(network, format!("{} is retiring or in an unknown state", id.target)));
                    }
                    Some(observed) if observed.state == PeeringState::Provisioning && (!repeats || observed.identities.len() == 2) =>
                        if history.is_some() {
                            peering.matches_recorded(&observed).ok_or_else(|| refuse(network, format!("{} has a different native identity", id.target)))?;
                        } else if !repeats {
                            claim.receive(id, receipt(network, &observed)?).await?;
                            peering = peering.with_recorded(&observed);
                            history = Some(observed);
                        },
                    _ => {
                        let request = claim.intend(id, Timestamp::now(), None).await?;
                        (intended, requested) = (true, true);
                        pending = match super::answered(claim, id, peering.create(request).await).await? {
                            Outcome::Pending { resource, operation } => {
                                announce(claim, id, resource, &operation).await?;
                                Some(operation)
                            }
                            Outcome::Ready(observed) => {
                                let unusable = matches!(observed.state, PeeringState::Deleting | PeeringState::Unknown);
                                if !repeats {
                                    claim.receive(id, receipt(network, &observed)?).await?;
                                    if history.is_none() {
                                        peering = peering.with_recorded(&observed);
                                        history = Some(observed);
                                    }
                                }
                                if unusable {
                                    return Err(refuse(network, format!("{} is retiring or in an unknown state", id.target)));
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

fn receipt(network: &Name, observed: &Peering) -> Result<NativeReceipt, DeploymentError> {
    evidence(observed.identities.first().ok_or_else(|| refuse(network, "the peering has no native identity"))?, observed)
}

async fn announce(claim: &mut Claim<'_, Deployed>, id: &OperationId, locator: String, operation: &zirbana_accounts::Operation) -> Result<(), DeploymentError> {
    Ok(claim.receive(id, NativeReceipt::ProviderOperation { locator, operation: serde_json::to_value(operation)? }).await?)
}
