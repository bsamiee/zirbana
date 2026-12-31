use core::{mem::discriminant, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::{StreamExt, future::join_all, stream::FuturesUnordered};
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::{Deadline, Observation, ProviderError, Refusal};

use crate::resources::{Occupant, Resource, overlap};
use crate::topology::{Declaration, Declared, Goal, NetworkSpec, Observed, Part, ResourceKey, Source, SubnetSpec, Topology};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Target {
    goal: Goal,
    key: ResourceKey,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Topology {
    pub async fn reconcile(&self, previous: Option<&Self>, limit: Duration) -> Result<Observed, ProviderError> {
        let deadline = Deadline::after(limit);
        (!deadline.left().is_zero()).ok_or(ProviderError::TimedOut)?;
        deadline.run(self.reconcile_before(previous, deadline)).await.ok_or_else(|| ProviderError::TimedOut.unconfirmed())?
    }

    pub async fn removals(&self, previous: &Self, observed: &Observed) -> Result<Observed, ProviderError> {
        let declared = self.succeeding(previous);
        let claims = declared.keys().iter().filter_map(|key| declared.claim(key)).collect_vec();
        let is_undeclared = |key: &ResourceKey| key.part != Part::Ingress && previous.claim(key).is_none_or(|claim| !claims.contains(&claim));
        let undeclared = previous.keys().into_iter().filter(is_undeclared).flat_map(|key| key.removal_keys()).filter(is_undeclared).collect::<BTreeSet<_>>();
        let mut obsolete = previous.observe(undeclared.iter().cloned()).await?;
        let removable = previous.due(Goal::Absent, undeclared, &obsolete)?.into_iter().map(|(key, _)| key).collect::<BTreeSet<_>>();
        let is_kept =
            |observation: &Observation<Resource>| observed.values().any(|current| current.identity == observation.identity && discriminant(&current.observed) == discriminant(&observation.observed));
        obsolete.retain(|key, observation| removable.contains(key) && !is_kept(observation));
        Ok(obsolete)
    }

    async fn reconcile_before(&self, previous: Option<&Self>, deadline: Deadline) -> Result<Observed, ProviderError> {
        let nothing = Self::default();
        let earlier = previous.unwrap_or(&nothing);
        let declared = self.succeeding(earlier);
        let observed = declared.observe(declared.keys()).await?;
        let (pending, obsolete) = (declared.pending(&observed)?, self.removals(earlier, &observed).await?);
        if pending.is_empty() && obsolete.is_empty() {
            return Ok(observed);
        }
        let (obstructed, obstacles) = obstructions(&pending, &observed, &obsolete);
        earlier.require_empty(&obsolete, &obstacles).await?;
        let unobstructed = pending.iter().filter(|key| !declared.follows(key, &obstructed)).cloned().collect::<BTreeSet<_>>();
        let at = |goal: Goal| move |key: &ResourceKey| Target { goal, key: key.clone() };
        let ordered = pending.iter().map(|key| {
            let needed = &declared.dependencies(key) & &pending;
            let leaving = obstacles.iter().copied().filter(|_| obstructed.contains(key));
            (at(Goal::Declared)(key), needed.iter().map(at(Goal::Declared)).chain(leaving.map(at(Goal::Absent))).collect())
        });
        let withdrawn = obsolete.keys().map(|key| {
            let users = obsolete.keys().filter(|user| earlier.dependencies(user).contains(key));
            let earlier_changes = if earlier.follows(key, &obstacles) { &unobstructed } else { &pending };
            (at(Goal::Absent)(key), users.map(at(Goal::Absent)).chain(earlier_changes.iter().map(at(Goal::Declared))).collect())
        });
        let targets = ordered.chain(withdrawn).collect::<BTreeMap<_, BTreeSet<_>>>();
        declared.converge(earlier, targets, observed, deadline).await?;
        declared.observe(declared.keys()).await
    }

    // --- [CHANGES]

    fn claim(&self, key: &ResourceKey) -> Option<(usize, &Source, Uuid)> {
        let Declaration { source, owner, .. } = self.declaration(key)?;
        Some((Arc::as_ptr(&self.networks.get(&key.network)?.account).addr(), source, owner))
    }

    fn succeeding(&self, earlier: &Self) -> Self {
        let networks = self.networks.iter().map(|(name, network)| {
            let Some(former) = earlier.networks.values().find(|former| former.spec.owner == network.spec.owner) else { return (name.clone(), network.clone()) };
            let subnets = network.spec.subnets.iter().map(|(prefix, subnet)| {
                let destinations = network.routes(*prefix).iter().map(|(destination, _)| *destination).collect::<BTreeSet<_>>();
                let is_undeclared = |destination: &IpNet| !destinations.is_empty() && !destinations.contains(destination);
                let removals = former.routes(*prefix).iter().map(|(destination, _)| *destination).filter(is_undeclared).map(|destination| (destination, None));
                (*prefix, SubnetSpec { routes: removals.chain(subnet.routes.clone()).collect(), ..subnet.clone() })
            });
            let spec = NetworkSpec { subnets: subnets.collect(), ..network.spec.clone() };
            (name.clone(), Declared::new(Arc::clone(&network.account), network.capabilities, spec, former.spec.ingress.is_some()))
        });
        Self::resolved(networks, self.machines.clone())
    }

    fn pending(&self, observed: &Observed) -> Result<BTreeSet<ResourceKey>, ProviderError> {
        let due = self.due(Goal::Declared, self.keys(), observed)?.into_iter().map(|(key, _)| key).collect::<BTreeSet<_>>();
        let outgrown = self.keys().into_iter().filter(|key| matches!(key.part, Part::Peering(_)) && !self.dependencies(key).is_disjoint(&due)).collect_vec();
        Ok(due.into_iter().chain(outgrown).collect())
    }

    fn follows(&self, key: &ResourceKey, others: &BTreeSet<&ResourceKey>) -> bool { others.contains(key) || self.dependencies(key).iter().any(|needed| self.follows(needed, others)) }

    async fn require_empty(&self, obsolete: &Observed, obstacles: &BTreeSet<&ResourceKey>) -> Result<(), ProviderError> {
        let gone = obsolete.values().map(|observation| observation.identity.id.as_str()).collect::<BTreeSet<_>>();
        let is_leaving = |occupant: &Occupant| match occupant {
            Occupant::Subnet(id) | Occupant::NatGateway(id) | Occupant::Peering(id) => gone.contains(id.as_str()),
            Occupant::Machine(_) | Occupant::Other(_) => false,
        };
        let emptied = obsolete.iter().filter_map(|(key, observation)| Some((key, self.supplier(&key.network)?, observation))).map(async |(key, account, observation)| {
            let id = observation.identity.id.as_str();
            let (occupants, refusal) = match &observation.observed {
                Resource::Network(_) => (account.contents(id).await?, Refusal::Foreign),
                Resource::Subnet(subnet) if obstacles.contains(key) => (account.occupants(&subnet.network, id).await?, Refusal::State("a new subnet takes over its range, so it has to leave first")),
                _ => return Ok(()),
            };
            let staying = occupants.iter().filter(|occupant| !is_leaving(occupant)).join(", ");
            staying.is_empty().ok_or_else(|| account.provider().refuse(format_args!("{staying} inside {key}"), refusal))
        });
        join_all(emptied).await.into_iter().collect()
    }

    // --- [EXECUTION]

    async fn converge(&self, earlier: &Self, mut targets: BTreeMap<Target, BTreeSet<Target>>, mut known: Observed, deadline: Deadline) -> Result<(), ProviderError> {
        let (mut running, mut failure) = (FuturesUnordered::new(), None);
        loop {
            let ready = targets.extract_if(.., |_, needed| needed.is_empty()).map(|(target, _)| target);
            running.extend(ready.map(|target| self.bring(earlier, target, known.clone(), deadline)));
            match running.next().await {
                Some((target, Ok(settled))) => {
                    known.extend(settled.0);
                    targets.values_mut().for_each(|needed| needed.retain(|other| *other != target));
                }
                Some((_, Err(error))) => failure = failure.or(Some(error)),
                None => break,
            }
        }
        let waiting = || {
            let Target { goal, key } = targets.keys().next()?;
            let topology = if *goal == Goal::Declared { self } else { earlier };
            Some(topology.supplier(&key.network)?.provider().refuse(key, Refusal::State("its change waits for itself")))
        };
        failure.or_else(waiting).map_or(Ok(()), Err)
    }

    async fn bring(&self, earlier: &Self, target: Target, known: Observed, deadline: Deadline) -> (Target, Result<Observed, ProviderError>) {
        let Target { goal, key } = &target;
        let settling = async {
            let (topology, observed) = if *goal == Goal::Declared { (self, known) } else { (earlier, earlier.observe([key.clone()]).await?) };
            let Some(part) = topology.planned(key, *goal, &observed) else { return Ok(Observed::default()) };
            part.settle(deadline.left()).await
        };
        let settled = settling.await;
        (target, settled)
    }
}

fn obstructions<'key>(pending: &'key BTreeSet<ResourceKey>, observed: &Observed, obsolete: &'key Observed) -> (BTreeSet<&'key ResourceKey>, BTreeSet<&'key ResourceKey>) {
    let is_obstructed = |key: &ResourceKey, former: &Observation<Resource>| {
        let network = observed.get(&key.beside(Part::Network)).map(|network| &network.identity.id);
        let former = former.observed.try_as_subnet_ref().filter(|former| Some(&former.network) == network);
        key.part.try_as_subnet_ref().zip(former).is_some_and(|(prefix, former)| former.prefixes.iter().any(|range| overlap(range, prefix)))
    };
    pending.iter().cartesian_product(obsolete.iter()).filter(|(key, (_, former))| is_obstructed(key, former)).map(|(key, (former, _))| (key, former)).unzip()
}
