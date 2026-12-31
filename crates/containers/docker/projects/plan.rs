use core::{fmt, num::NonZero, slice};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerUpdateBody, NetworkCreateRequest, Volume, VolumeCreateRequest};
use futures::{StreamExt, stream::FuturesUnordered};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use petgraph::unionfind::UnionFind;
use zirbana_registry::PinnedImage;

use self::planner::Planner;
use crate::client::ProjectClient;
use crate::containers::files::{Edit, EditError};
use crate::containers::{Container, comparison::Difference, specification::ContainerSpec, succession::Order};
use crate::errors::{DockerError, reject_conflicts};
use crate::networks::Membership;
use crate::ownership::{Conflict, ConflictReason, Project, Resource};
use crate::projects::Observation;
use crate::projects::replacement::{Handover, Member, Replacement};

// --- [MODULES] -------------------------------------------------------------------------

mod conflicts;
mod planner;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Desired {
    pub containers: Vec<NEVec<ContainerSpec>> = Vec::new(),
    pub serving: BTreeSet<String> = BTreeSet::new(),
    pub ready: BTreeSet<String> = BTreeSet::new(),
    pub restarting: BTreeSet<String> = BTreeSet::new(),
    pub removed_volumes: BTreeSet<String> = BTreeSet::new(),
    pub home: Option<String> = None,
    pub keeps_undeclared: bool = false,
    pub admits_foreign_endpoints: bool = false,
}

impl From<ContainerSpec> for Desired {
    fn from(spec: ContainerSpec) -> Self { Self { containers: vec![nev![spec]], .. } }
}

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Provide(Provision),
    Install(NEVec<Member>),
    Keep { id: String, spec: Box<ContainerSpec>, adjustments: Vec<Adjustment> },
    Settle(BTreeMap<String, Handover>),
    Remove(Removal),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Provision {
    Image(PinnedImage),
    Network(Box<NetworkCreateRequest>),
    Volume(Box<VolumeCreateRequest>),
}

#[derive(Debug, Clone, PartialEq, derive_more::Display)]
pub enum Adjustment {
    #[display("change its limits")]
    Limits(Box<ContainerUpdateBody>),
    #[display("change its networks")]
    Networks(Membership),
    #[display("change its files")]
    Files(Edit),
    #[display("start")]
    Start,
    #[display("wait until it is ready")]
    Probe,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Removal {
    Container(Box<Container>),
    Network { name: String, id: String },
    Volume(Box<Volume>),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Interruption {
    #[default]
    None,
    Connections,
    Service,
}

impl From<Option<Order>> for Interruption {
    fn from(order: Option<Order>) -> Self {
        match order {
            None => Self::None,
            Some(Order::StartFirst) => Self::Connections,
            Some(Order::StopFirst) => Self::Service,
        }
    }
}

// --- [STEPS]

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub resources: NEVec<Resource>,
    pub change: Change,
    pub needs: BTreeSet<Resource> = BTreeSet::new(),
    pub interruption: Interruption = Interruption::None,
}

impl Step {
    const fn is_provision(&self) -> bool { matches!(self.change, Change::Provide(_)) }

    const fn is_removal(&self) -> bool { matches!(self.change, Change::Remove(_)) }

    pub const fn is_unchanged(&self) -> bool { matches!(&self.change, Change::Keep { adjustments, .. } if adjustments.is_empty()) }

    pub fn members(&self) -> &[Member] { if let Change::Install(members) = &self.change { members.as_ref() } else { &[] } }

    pub fn adjustments(&self) -> &[Adjustment] { if let Change::Keep { adjustments, .. } = &self.change { adjustments } else { &[] } }

    fn provides(&self, needs: &BTreeSet<Resource>) -> bool { self.resources.iter().any(|resource| needs.contains(resource)) }
}

impl fmt::Display for Step {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let named = self.resources.iter().format(", ");
        match &self.change {
            Change::Provide(Provision::Image(_)) => write!(out, "pull {named}"),
            Change::Provide(Provision::Network(_) | Provision::Volume(_)) => write!(out, "create {named}"),
            Change::Install(members) => {
                let installed = members.iter().format_with(", ", |Member { spec, predecessor, reasons, .. }, write| match predecessor {
                    None => write(&format_args!("create container `{}`", spec.name)),
                    Some(_) => write(&format_args!("replace container `{}` ({})", spec.name, reasons.iter().format(", "))),
                });
                write!(out, "{installed}")
            }
            Change::Keep { .. } if self.is_unchanged() => write!(out, "leave {named} as it is"),
            Change::Keep { adjustments, .. } => write!(out, "{named}: {}", adjustments.iter().format(", ")),
            Change::Settle(_) => write!(out, "settle {named}"),
            Change::Remove(_) => write!(out, "remove {named}"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    pub steps: Vec<Step> = Vec::new(),
}

#[derive(Debug)]
pub struct Applied<E = DockerError> {
    pub completed: BTreeMap<Resource, String>,
    pub failed: Vec<(Resource, E)>,
    pub withheld: BTreeMap<Resource, BTreeSet<Resource>>,
}

impl Applied {
    pub fn into_result(self) -> Result<BTreeMap<Resource, String>, DockerError> {
        let Self { completed, failed, .. } = self;
        DockerError::all(failed.into_iter().map(|(_, failure)| failure)).map(|()| completed)
    }
}

impl Plan {
    pub fn new(project: &Project, desired: &Desired, observed: &Observation) -> Result<Self, DockerError> { Planner::new(project, desired, observed).plan() }

    pub fn installed(&self) -> impl Iterator<Item = &Member> { self.steps.iter().flat_map(Step::members) }

    pub fn replacement(&self, name: &str) -> Option<&Member> { self.installed().find(|member| member.predecessor.is_some() && member.spec.name == name) }

    pub fn step(&self, resource: &Resource) -> Option<&Step> { self.steps.iter().find(|step| step.resources.contains(resource)) }

    // --- [PARTS]

    fn divided(self) -> (Vec<Step>, Vec<Step>) { self.steps.into_iter().partition(Step::is_provision) }

    pub fn select(self, chosen: impl Fn(&Resource) -> bool) -> Result<Self, DockerError> {
        let (provisions, mut steps) = self.divided();
        let outside = steps.iter().flat_map(|step| &step.resources).filter(|resource| !chosen(resource)).cloned().collect::<BTreeSet<_>>();
        steps.retain(|step| step.resources.iter().any(&chosen) && (!step.is_removal() || step.needs.is_disjoint(&outside)));
        let refused = steps.iter().flat_map(|step| {
            let subject = step.resources.iter().find(|resource| chosen(resource)).unwrap_or_else(|| step.resources.first());
            let missing = step.resources.iter().chain(&step.needs).filter(|resource| outside.contains(resource));
            missing.map(move |needed| Conflict { resource: subject.clone(), reason: ConflictReason::Unselected(needed.clone()) })
        });
        reject_conflicts(refused.collect())?;
        Ok(Self { steps: with_prerequisites(&provisions, steps) })
    }

    fn split_removals(self) -> (Self, Vec<Step>) {
        let needed = prerequisites(self.steps.iter().filter(|step| !step.is_removal()));
        let (changing, removals) = self.steps.into_iter().partition(|step| !step.is_removal() || step.provides(&needed));
        (Self { steps: changing }, removals)
    }

    pub fn without_removals(self) -> Self { self.split_removals().0 }

    pub fn removals(self) -> Self {
        let (changing, mut removals) = self.split_removals();
        let pending = changing.steps.into_iter().flat_map(|step| step.resources).collect::<BTreeSet<_>>();
        removals.retain(|step| step.needs.is_disjoint(&pending));
        Self { steps: removals }
    }

    pub fn separate<K: Ord>(self, owner: impl Fn(&Resource) -> Option<K>) -> Vec<(BTreeSet<K>, Self)> {
        let (provisions, steps) = self.divided();
        let provided = provisions.iter().flat_map(|step| &step.resources).collect::<BTreeSet<_>>();
        let (mut parts, mut owned, mut touched) = (UnionFind::new(steps.len()), BTreeMap::new(), BTreeMap::new());
        for (position, step) in steps.iter().enumerate() {
            let by_owner = step.resources.iter().filter_map(&owner).filter_map(|owner| owned.insert(owner, position)).collect::<Vec<_>>();
            let by_resource = step.resources.iter().chain(step.needs.iter().filter(|need| !provided.contains(need))).filter_map(|resource| touched.insert(resource, position));
            by_owner.into_iter().chain(by_resource).for_each(|earlier| _ = parts.union(earlier, position));
        }
        let labels = parts.into_labeling();
        let grouped = steps.into_iter().zip(labels).map(|(step, part)| (part, step)).into_group_map().into_iter().collect::<BTreeMap<_, _>>();
        grouped.into_values().map(|part| (part.iter().flat_map(|step| &step.resources).filter_map(&owner).collect(), Self { steps: with_prerequisites(&provisions, part) })).collect()
    }

    // --- [EXECUTION]

    pub async fn execute<E>(self, bound: NonZero<usize>, apply: impl AsyncFn(Step) -> Result<Vec<String>, NEVec<E>>) -> Applied<E> {
        let mut outstanding = self.steps.iter().flat_map(|step| &step.resources).cloned().collect::<BTreeSet<_>>();
        let (mut waiting, mut running) = (self.steps, FuturesUnordered::new());
        let (mut completed, mut failed, mut withheld) = (BTreeMap::new(), Vec::new(), BTreeMap::new());
        loop {
            let free = bound.get().saturating_sub(running.len());
            let ready = waiting.extract_if(.., |step| step.needs.is_disjoint(&outstanding)).take(free);
            running.extend(ready.map(async |step| (step.resources.clone(), apply(step).await)));
            match running.next().await {
                Some((resources, Ok(ids))) => {
                    resources.iter().for_each(|resource| _ = outstanding.remove(resource));
                    completed.extend(resources.into_iter().zip(ids));
                }
                Some((resources, Err(faults))) => {
                    let subject = resources.first().clone();
                    withheld.extend(resources.into_iter().skip(1).map(|resource| (resource, BTreeSet::from([subject.clone()]))));
                    failed.extend(faults.into_iter().map(|fault| (subject.clone(), fault)));
                }
                None => break,
            }
        }
        withheld.extend(waiting.into_iter().flat_map(|step| {
            let needs = &step.needs & &outstanding;
            step.resources.into_iter().map(move |resource| (resource, needs.clone()))
        }));
        withheld.iter().for_each(|(resource, needs)| tracing::warn!(%resource, needs = needs.iter().join(", "), "left as it was, as a change it needs failed"));
        Applied { completed, failed, withheld }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn prerequisites<'step>(steps: impl IntoIterator<Item = &'step Step>) -> BTreeSet<Resource> { steps.into_iter().flat_map(|step| step.needs.iter().cloned()).collect() }

fn with_prerequisites(provisions: &[Step], steps: Vec<Step>) -> Vec<Step> {
    let needed = prerequisites(&steps);
    provisions.iter().filter(|provision| provision.provides(&needed)).cloned().chain(steps).collect()
}

// --- [CONVERGENCE]

impl ProjectClient {
    pub async fn converge(&self, desired: &Desired) -> Result<BTreeMap<Resource, String>, DockerError> {
        let is_desired = |unit: &str| desired.containers.iter().flatten().flat_map(ContainerSpec::names).any(|name| name == unit);
        self.recover_each(|replacement| is_desired(replacement.name())).await?;
        let observed = Box::pin(self.observe()).await?;
        Box::pin(self.apply(self.plan(desired, &observed)?, at_once)).await.into_result()
    }

    pub async fn install(&self, spec: &ContainerSpec) -> Result<String, DockerError> {
        let mut applied = Box::pin(self.converge(&Desired { keeps_undeclared: true, ..spec.clone().into() })).await?;
        applied.remove(&Resource::Container(spec.name.clone())).ok_or_else(|| DockerError::missing(&spec.name))
    }

    pub fn plan(&self, desired: &Desired, observed: &Observation) -> Result<Plan, DockerError> { Plan::new(&self.project, desired, observed) }

    pub async fn apply<E: From<DockerError>>(&self, plan: Plan, before_stop: impl AsyncFn(&[Container]) -> Result<(), E>) -> Applied<E> {
        self.abandoned().await;
        plan.execute(self.concurrency, async |step| Box::pin(self.change(step, &before_stop)).await).await
    }

    async fn change<E: From<DockerError>>(&self, step: Step, before_stop: &impl AsyncFn(&[Container]) -> Result<(), E>) -> Result<Vec<String>, NEVec<E>> {
        let changed = match step.change {
            Change::Install(members) => return self.replace(members, before_stop).await,
            Change::Keep { id, adjustments, .. } if adjustments.is_empty() && step.needs.is_empty() => Ok(vec![id]),
            Change::Keep { id, spec, adjustments } => return self.adjust(id, *spec, adjustments, before_stop).await,
            Change::Provide(provision) => self.provide(provision).await.map(|id| vec![id]),
            Change::Settle(transactions) => {
                let asked = |replacement: &Replacement| transactions.get(&replacement.id).copied();
                self.settle_each(|replacement| asked(replacement).is_some(), asked).await.map(|_| Vec::new())
            }
            Change::Remove(removal) => {
                if let Removal::Container(container) = &removal
                    && container.is_active()
                {
                    before_stop(slice::from_ref(container)).await.map_err(NEVec::new)?;
                }
                self.remove_object(removal).await.map(|id| vec![id])
            }
        };
        changed.map_err(|failure| NEVec::new(failure.into()))
    }

    async fn provide(&self, provision: Provision) -> Result<String, DockerError> {
        match provision {
            Provision::Image(image) => self.acquire(&image, None).await.map(|image| image.id.to_string()),
            Provision::Network(request) => {
                let client = self.clone();
                self.finishing(Box::pin(async move { client.ensure_network(*request).await })).await
            }
            Provision::Volume(request) => self.ensure_volume(*request).await.map(|volume| volume.name),
        }
    }

    async fn adjust<E: From<DockerError>>(
        &self,
        id: String,
        spec: ContainerSpec,
        adjustments: Vec<Adjustment>,
        before_stop: &impl AsyncFn(&[Container]) -> Result<(), E>,
    ) -> Result<Vec<String>, NEVec<E>> {
        let adjusting = async {
            let held = self.current(&id).await?.ok_or_else(|| DockerError::missing(&spec.name))?;
            let mut running = held.id.clone();
            for adjustment in adjustments {
                match adjustment {
                    Adjustment::Limits(limits) => self.update(&held.id, *limits).await?,
                    Adjustment::Networks(membership) => self.change_networks(&held.id, &membership).await?,
                    Adjustment::Files(edit) => self.edit(&spec, &held.id, edit).await?,
                    Adjustment::Start => running = self.resume(&spec, &held).await?,
                    Adjustment::Probe => self.wait_ready(&spec, &held.id).await?,
                }
            }
            Ok::<_, EditError>(running)
        };
        match adjusting.await {
            Ok(running) => Ok(vec![running]),
            Err(EditError::Undone(failure)) => Err(NEVec::new(failure.into())),
            Err(EditError::Stranded { failure, former }) => {
                let restored = self.replace(nev![Member { spec: *former, predecessor: Some(id), reasons: vec![Difference::Files], .. }], before_stop).await;
                let mut failures = NEVec::new(E::from(failure));
                failures.extend(restored.err().into_iter().flatten());
                Err(failures)
            }
        }
    }
}

pub async fn at_once(_: &[Container]) -> Result<(), DockerError> { Ok(()) }
