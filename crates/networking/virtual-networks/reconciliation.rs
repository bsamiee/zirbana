use core::{error::Error, mem::discriminant, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{sync::Arc, sync::nonpoison::Mutex};

use futures::future::join_all;
use ipnet::IpNet;
use itertools::Itertools;
use tokio_util::sync::CancellationToken;
use zirbana_accounts::{Deadline, Observation, ProviderError, Refusal, Supplier};
use zirbana_provisioning::errors::Failure;
use zirbana_provisioning::execution::{Run, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph, Reason};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::resources::Resources;

use crate::group::{Group, Members};
use crate::resources::{Occupant, Resource, overlap};
use crate::topology::{Declared, Goal, NetworkSpec, Observed, Part, ResourceKey, SubnetSpec, Topology};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct Parts;

impl Resources for Parts {
    type Address = ResourceKey;
    type Work = ();
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Topology {
    pub async fn reconcile(&self, previous: Option<&Self>, limit: Duration) -> Result<Observed, ProviderError> {
        let deadline = Deadline::after(limit);
        (!deadline.left().is_zero()).ok_or(ProviderError::TimedOut)?;
        deadline.run(self.reconcile_before(previous, deadline)).await.ok_or_else(|| ProviderError::TimedOut.unconfirmed())?
    }

    pub async fn removals(&self, previous: &Self, observed: &Observed) -> Result<Observed, ProviderError> {
        let (declared, empty) = (self.succeeding(previous), Observed::default());
        let claims = declared.keys().iter().filter_map(|key| Some(declared.plan(key, &empty)?.claim())).collect_vec();
        let is_undeclared = |key: &ResourceKey| key.part != Part::Ingress && previous.plan(key, &empty).is_none_or(|plan| !claims.contains(&plan.claim()));
        let undeclared = previous.keys().into_iter().filter(is_undeclared).flat_map(|key| key.removal_keys()).filter(is_undeclared).collect::<BTreeSet<_>>();
        let mut obsolete = previous.observe(undeclared.iter().cloned()).await?;
        let removable = previous.actions(Goal::Absent, undeclared, &obsolete)?.into_iter().map(|(key, ..)| key).collect::<BTreeSet<_>>();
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
        let first = declared.without_subnets(&obstructed);
        let removable = if obstructed.is_empty() { obsolete.keys().cloned().collect() } else { obstacles };
        let unobstructed = first.pending(&observed)?.into_iter().filter(|key| !first.needs(key, &obstructed)).collect();
        first.converge(Goal::Declared, &unobstructed, observed, deadline.left()).await?;
        earlier.converge(Goal::Absent, &removable, obsolete, deadline.left()).await?;
        if removable.is_empty() { first.observe(first.keys()).await } else { Box::pin(self.reconcile_before(previous, deadline)).await }
    }

    // --- [CHANGES]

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

    fn without_subnets(&self, obstructed: &BTreeSet<ResourceKey>) -> Self {
        let networks = self.networks.iter().map(|(name, network)| {
            let is_free = |prefix: &IpNet| !obstructed.contains(&ResourceKey { part: Part::Subnet(*prefix), network: name.clone() });
            let subnets = network.spec.subnets.iter().filter(|(prefix, _)| is_free(prefix)).map(|(prefix, subnet)| (*prefix, subnet.clone()));
            let spec = NetworkSpec { subnets: subnets.collect(), ..network.spec.clone() };
            (name.clone(), Declared::new(Arc::clone(&network.account), network.capabilities, spec, network.closes))
        });
        Self::resolved(networks, self.machines.clone())
    }

    fn pending(&self, observed: &Observed) -> Result<BTreeSet<ResourceKey>, ProviderError> {
        let due = self.actions(Goal::Declared, self.keys(), observed)?.into_iter().map(|(key, ..)| key).collect::<BTreeSet<_>>();
        let outgrown = self.keys().into_iter().filter(|key| matches!(key.part, Part::Peering(_)) && !self.dependencies(key).is_disjoint(&due)).collect_vec();
        Ok(due.into_iter().chain(outgrown).collect())
    }

    fn needs(&self, key: &ResourceKey, absent: &BTreeSet<ResourceKey>) -> bool { self.dependencies(key).iter().any(|needed| absent.contains(needed) || self.needs(needed, absent)) }

    async fn require_empty(&self, obsolete: &Observed, obstacles: &BTreeSet<ResourceKey>) -> Result<(), ProviderError> {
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

    async fn converge(&self, goal: Goal, keys: &BTreeSet<ResourceKey>, observed: Observed, limit: Duration) -> Result<(), ProviderError> {
        let listed = if goal == Goal::Declared { keys.clone() } else { observed.keys().cloned().collect() };
        let needs = listed.iter().map(|key| (key, self.dependencies(key))).collect::<BTreeMap<_, _>>();
        let changes = needs.iter().map(|(&key, needed)| {
            let dependencies = match goal {
                Goal::Absent | Goal::Released => needs.iter().filter(|(_, uses)| uses.contains(key)).map(|(&user, _)| (user.clone(), BTreeSet::new())).collect(),
                Goal::Declared => (needed & &listed).into_iter().map(|key| (key, BTreeSet::new())).collect(),
            };
            Change::<Parts> { address: key.clone(), action: Action::Update, reason: Reason::Requested, work: (), dependencies, recorded: false, within: Some(limit), .. }
        });
        let unfinished = |key: &ResourceKey, error: Box<dyn Error + Send + Sync>| Some(ProviderError::sdk(self.supplier(&key.network)?.provider(), "reconcile the networks")(error).unconfirmed());
        let graph = match Graph::new(changes, []) {
            Ok(graph) => graph.select(|change| keys.contains(&change.address)).0,
            Err(invalid) => return keys.first().and_then(|key| unfinished(key, invalid.into())).map_or(Ok(()), Err),
        };
        let known = Mutex::new(observed);
        let run = Run { limit: NonZero::<usize>::MAX, stop: CancellationToken::new(), .. };
        let advancing = graph.execute(&run, async |step| {
            if let Some(group) = Group::new(self, [step.change.address.clone()], goal).map(|group| group.beside(known.lock().clone())) {
                match goal {
                    Goal::Absent | Goal::Released => group.remove(step, None).await?,
                    Goal::Declared => {
                        let members = step.change(&group as &dyn Supplier<Members>, &group.reference(step.request.id), (), None).await?.observed;
                        known.lock().extend(members.parts.0);
                    }
                }
            }
            Ok::<_, Failure<ResourceKey, ProviderError>>(Outputs::default())
        });
        let failure = advancing.await.unfinished.into_iter().find_map(|(key, ended)| match ended {
            Unfinished::Failed(Failure::Effect(error)) | Unfinished::Pending(Failure::Effect(error)) => Some(error),
            Unfinished::Failed(failure) | Unfinished::Pending(failure) => unfinished(&key, failure.into()),
            Unfinished::Withheld(_) => None,
        });
        failure.map_or(Ok(()), Err)
    }
}

fn obstructions(pending: &BTreeSet<ResourceKey>, observed: &Observed, obsolete: &Observed) -> (BTreeSet<ResourceKey>, BTreeSet<ResourceKey>) {
    let is_obstructed = |key: &ResourceKey, former: &Observation<Resource>| {
        let network = observed.get(&key.beside(Part::Network)).map(|network| &network.identity.id);
        let former = former.observed.try_as_subnet_ref().filter(|former| Some(&former.network) == network);
        key.part.try_as_subnet_ref().zip(former).is_some_and(|(prefix, former)| former.prefixes.iter().any(|range| overlap(range, prefix)))
    };
    let pairs = pending.iter().cartesian_product(obsolete.iter()).filter(|(key, (_, former))| is_obstructed(key, former));
    pairs.map(|(key, (former, _))| (key.clone(), former.clone())).unzip()
}
