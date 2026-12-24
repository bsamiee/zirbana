use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::reference::Id;
use zirbana_accounts::Identity;
use zirbana_state::environment::Snapshot;
use zirbana_state::journal::{OperationAction, OperationId, OperationTarget};
use zirbana_virtual_networks::networks;
use zirbana_virtual_networks::peerings::{Peering, PeeringState, Peerings};
use zirbana_virtual_networks::routes::NextHop;

use super::provider_network::ProviderNetwork;
use super::{Topology, allocated, keep, refuse, settled};
use crate::DeploymentError;
use crate::provisioning::{Provisioning, Resource, Steps, allocation, recorded, refused, sent, submission};
use crate::record::Deployed;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(transparent)]
struct PeeringRemoval {
    #[serde(skip)]
    identity: Identity,
    peering: Peering,
}

impl Resource for PeeringRemoval {
    fn identity(&self) -> Identity { self.identity.clone() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

pub(super) async fn observe(
    topology: &Topology<'_>,
    local: &ProviderNetwork<'_>,
    actual: Option<&networks::Network>,
    state: Option<&Snapshot<Deployed>>,
) -> Result<BTreeMap<Name, Option<Peering>>, DeploymentError> {
    let mut observed = BTreeMap::new();
    for name in local.declared.peers.iter().map(Id::name) {
        let remote = topology.open(topology.declared(name)?).await?.ok_or_else(|| refuse(name, "native peering requires a provider network"))?;
        let available = remote.read().await?.filter(|opposite| opposite.ready && remote.matches(opposite));
        let current = match actual.filter(|current| current.ready).zip(available.as_ref()) {
            Some((actual, available)) => {
                let mut sides = [(local, actual), (&remote, available)];
                sides.sort_by_key(|(side, _)| side.declared.id.name());
                let held = state.map(|state| recorded(state, &target(local.declared, remote.declared))).transpose()?.flatten();
                between(sides, held.as_ref())?.read().await?
            }
            None => None,
        };
        observed.insert(name.clone(), current);
    }
    Ok(observed)
}

fn between([(left, first), (right, second)]: [(&ProviderNetwork<'_>, &networks::Network); 2], held: Option<&Peering>) -> Result<Peerings, DeploymentError> {
    let peering = Peerings::between((&left.networks, first), (&right.networks, second))?;
    Ok(match held {
        Some(held) => peering.with_recorded(held),
        None => peering,
    })
}

fn target(left: &Vpc, right: &Vpc) -> OperationTarget {
    let (network, peer) = (left.id.name().min(right.id.name()), left.id.name().max(right.id.name()));
    OperationTarget::Peering { network: network.clone(), peer: peer.clone() }
}

pub(super) fn ranges<'environment>(environment: &'environment Environment, local: &'environment Vpc) -> impl Iterator<Item = (&'environment Vpc, IpNet)> {
    let peers = environment.networks.iter().filter(|remote| local.peers.contains(&remote.id) || remote.peers.contains(&local.id));
    peers.flat_map(|remote| remote.subnets.iter().filter(|subnet| !subnet.machines.is_empty()).map(move |subnet| (remote, subnet.cidr)))
}

pub(super) fn routes(environment: &Environment, local: &Vpc, state: &Snapshot<Deployed>) -> Result<BTreeMap<IpNet, NextHop>, DeploymentError> {
    let mut routes = BTreeMap::new();
    for (remote, range) in ranges(environment, local) {
        let target = target(local, remote);
        let active = recorded::<Peering>(state, &target)?.filter(|native| native.state == PeeringState::Active).and_then(|native| native.identities.into_iter().next());
        let native = active.ok_or_else(|| refused(&target, "has no active native receipt"))?;
        routes.insert(range, NextHop::Peering(native)).is_none().ok_or_else(|| refuse(local.id.name(), format!("multiple peers claim the route to {range}")))?;
    }
    Ok(routes)
}

// --- [CONVERGENCE]

pub(super) async fn reconcile(topology: &Topology<'_>, run: &mut Provisioning<'_, '_>) -> Result<BTreeSet<(Name, Name)>, DeploymentError> {
    let (mut failures, mut active) = (Vec::new(), BTreeSet::new());
    for local in &topology.environment.networks {
        for remote in &local.peers {
            let target = target(local, topology.declared(remote.name())?);
            let connected = Box::pin(connect(topology, run, &target)).await;
            if let (Some(true), OperationTarget::Peering { network, peer }) = (keep(&mut failures, local.id.name(), connected)?, target) {
                active.insert((network, peer));
            }
        }
    }
    settled(failures).map(|()| active)
}

pub(super) async fn connect(topology: &Topology<'_>, run: &mut Provisioning<'_, '_>, target: &OperationTarget) -> Result<bool, DeploymentError> {
    let (peering, _) = opened(topology, run.state(), target).await?;
    let steps = Steps::of(
        async |_| Ok(peering.read().await?),
        |found, _| found.is_some_and(|found| found.state == PeeringState::Active),
        async |found, request| match found.map(|found| found.state) {
            Some(PeeringState::Deleting | PeeringState::Unknown) => Err(refused(target, "is retiring or in an unknown state")),
            _ => Ok(sent(peering.create(request).await?)),
        },
        async |operation| peering.status(operation).await,
    );
    Ok(run.ensure((target, OperationAction::Create, false), Steps { repeats: true, ..steps }).await?.is_some())
}

pub(super) async fn find(topology: &Topology<'_>, state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<String>, DeploymentError> {
    let (peering, held) = opened(topology, state, target).await?;
    Ok(current(&peering, held.as_ref(), target).await?.and_then(|found| found.identities.into_iter().next()))
}

pub(super) async fn disconnect(topology: &Topology<'_>, run: &mut Provisioning<'_, '_>, target: &OperationTarget) -> Result<OperationId, DeploymentError> {
    let (peering, held) = opened(topology, run.state(), target).await?;
    let identity = allocation(run.state(), target)?.and_then(|allocation| allocation.identity);
    let steps = Steps::of(
        async |_| Ok(current(&peering, held.as_ref(), target).await?.map(|found| PeeringRemoval { identity: identity.clone().unwrap_or_else(|| found.identity()), peering: found })),
        |found, _| found.is_none(),
        async |found, request| match held.as_ref().or_else(|| found.map(|found| &found.peering)) {
            Some(expected) => Ok(submission(None, peering.delete(expected, request).await?)),
            None => Ok(submission(None, None)),
        },
        async |operation| peering.status(operation).await,
    );
    run.retire(target, Steps { repeats: true, ..steps }).await
}

async fn current(peering: &Peerings, held: Option<&Peering>, target: &OperationTarget) -> Result<Option<Peering>, DeploymentError> {
    let found = peering.read().await?;
    let unchanged = held.zip(found.as_ref()).is_none_or(|(held, found)| found.identities.iter().all(|identity| held.identities.contains(identity)));
    unchanged.then_some(found).ok_or_else(|| refused(target, "has a different native peering identity"))
}

async fn opened(topology: &Topology<'_>, state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<(Peerings, Option<Peering>), DeploymentError> {
    let OperationTarget::Peering { network, peer } = target else { return Err(refused(target, "is not a peering")) };
    let scopes = topology.open(topology.declared(network)?).await?.zip(topology.open(topology.declared(peer)?).await?);
    let (left, right) = scopes.ok_or_else(|| refuse(network, "native peering requires two provider networks"))?;
    let (first, second) = (allocated(state, network, &left.target())?, allocated(state, peer, &right.target())?);
    let held = recorded::<Peering>(state, target)?;
    Ok((between([(&left, &first), (&right, &second)], held.as_ref())?, held))
}

pub(super) async fn retire_obsolete(topology: &Topology<'_>, run: &mut Provisioning<'_, '_>) -> Result<(), DeploymentError> {
    let declared = |name: &Name| topology.environment.networks.iter().find(|candidate| candidate.id.name() == name);
    let journal = run.state().journal();
    let recorded = journal.iter().filter_map(|(id, _)| match &id.target {
        OperationTarget::Peering { network, peer } => {
            let (left, right) = declared(network).zip(declared(peer))?;
            (!left.peers.contains(&right.id) && !right.peers.contains(&left.id) && journal.current(&id.target).is_some()).then(|| (id.target.clone(), network.clone()))
        }
        _ => None,
    });
    let retiring = recorded.unique_by(|(target, _)| target.to_string()).collect::<Vec<_>>();
    let mut failures = Vec::new();
    for (target, network) in retiring {
        let removed = Box::pin(disconnect(topology, run, &target)).await;
        keep(&mut failures, &network, removed)?;
    }
    settled(failures)
}
