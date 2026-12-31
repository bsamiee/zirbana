use core::{fmt, num::NonZero, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerUpdateBody, NetworkCreateRequest, Volume, VolumeCreateRequest};
use futures::{StreamExt, future::OptionFuture, stream::FuturesUnordered};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use petgraph::unionfind::UnionFind;
use uuid::Uuid;
use zirbana_registry::PinnedImage;

use self::planner::Planner;
use crate::client::ProjectClient;
use crate::containers::files::{Edit, EditError};
use crate::containers::{Container, comparison::Difference, specification::ContainerSpec, succession::Order};
use crate::errors::{DockerError, reject_conflicts};
use crate::networks::Membership;
use crate::ownership::{Conflict, ConflictReason, Project, Resource};
use crate::projects::Observation;
use crate::projects::replacement::{Handover, Member, Stage};

// --- [MODULES] -------------------------------------------------------------------------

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
}

impl Desired {
    fn specs(&self) -> impl Iterator<Item = &ContainerSpec> { self.containers.iter().flatten() }
}

impl From<ContainerSpec> for Desired {
    fn from(spec: ContainerSpec) -> Self { Self { containers: vec![nev![spec]], .. } }
}

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Pull(PinnedImage),
    CreateNetwork(Box<NetworkCreateRequest>),
    CreateVolume(Box<VolumeCreateRequest>),
    Install(NEVec<Member>),
    Keep { id: String, spec: Box<ContainerSpec>, adjustments: Vec<Adjustment> },
    RemoveContainer(Box<Container>),
    RemoveNetwork { name: String, id: String },
    RemoveVolume(Box<Volume>),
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
    pub settles: BTreeMap<Uuid, Handover> = BTreeMap::new(),
    pub needs: BTreeSet<Resource> = BTreeSet::new(),
    pub interruption: Interruption = Interruption::None,
}

impl Step {
    pub const fn is_removal(&self) -> bool { matches!(self.change, Change::RemoveContainer(_) | Change::RemoveNetwork { .. } | Change::RemoveVolume(_)) }

    pub const fn is_unchanged(&self) -> bool { self.settles.is_empty() && matches!(&self.change, Change::Keep { adjustments, .. } if adjustments.is_empty()) }

    pub fn members(&self) -> &[Member] { if let Change::Install(members) = &self.change { members.as_ref() } else { &[] } }

    pub fn adjustments(&self) -> &[Adjustment] { if let Change::Keep { adjustments, .. } = &self.change { adjustments } else { &[] } }

    fn provides(&self, needs: &BTreeSet<Resource>) -> bool { self.resources.iter().any(|resource| needs.contains(resource)) }
}

impl fmt::Display for Step {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let named = self.resources.iter().format(", ").to_string();
        self.settles.values().try_for_each(|handover| write!(out, "{handover} of {named}, then "))?;
        let installed = |Member { spec, predecessor, reasons, .. }: &Member| match predecessor {
            None => format!("create container `{}`", spec.name),
            Some(_) => format!("replace container `{}` ({})", spec.name, reasons.iter().format(", ")),
        };
        match &self.change {
            Change::Pull(_) => write!(out, "pull {named}"),
            Change::CreateNetwork(_) | Change::CreateVolume(_) => write!(out, "create {named}"),
            Change::Install(members) => write!(out, "{}", members.iter().map(installed).format(", ")),
            Change::Keep { adjustments, .. } if adjustments.is_empty() => write!(out, "leave {named} as it is"),
            Change::Keep { adjustments, .. } => write!(out, "{named}: {}", adjustments.iter().format(", ")),
            Change::RemoveContainer(_) | Change::RemoveNetwork { .. } | Change::RemoveVolume(_) => write!(out, "remove {named}"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    pub steps: Vec<Step> = Vec::new(),
    pub provisions: Vec<Step> = Vec::new(),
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

impl<E> Applied<E> {
    pub fn causes(&self, container: &str) -> impl Iterator<Item = &(Resource, E)> {
        let (mut awaited, mut open) = (BTreeSet::new(), vec![Resource::Container(container.to_owned())]);
        while let Some(resource) = open.pop() {
            open.extend(self.withheld.get(&resource).into_iter().flatten().filter(|need| !awaited.contains(*need)).cloned());
            awaited.insert(resource);
        }
        self.failed.iter().filter(move |(resource, _)| awaited.contains(resource))
    }
}

impl Plan {
    pub fn new(project: &Project, desired: &Desired, observed: &Observation) -> Result<Self, DockerError> { Planner::new(project, desired, observed).plan() }

    pub fn containers(&self) -> impl Iterator<Item = &str> { self.steps.iter().flat_map(|step| &step.resources).filter_map(Resource::container) }

    pub fn installed(&self) -> impl Iterator<Item = &Member> { self.steps.iter().flat_map(Step::members) }

    pub fn replacement(&self, name: &str) -> Option<&Member> { self.installed().find(|member| member.predecessor.is_some() && member.spec.name == name) }

    pub fn with_provisions(&self) -> impl Iterator<Item = &Step> {
        let needed = self.steps.iter().flat_map(|step| step.needs.iter().cloned()).collect::<BTreeSet<_>>();
        self.provisions.iter().filter(move |provision| provision.provides(&needed)).chain(&self.steps)
    }

    pub fn step(&self, resource: &Resource) -> Option<&Step> { self.with_provisions().find(|step| step.resources.contains(resource)) }

    // --- [PARTS]

    pub fn select(self, chosen: impl Fn(&str) -> bool) -> Result<Self, DockerError> {
        let Self { mut steps, provisions } = self;
        let is_chosen = |resource: &Resource| resource.container().is_none_or(&chosen);
        let outside = steps.iter().flat_map(|step| &step.resources).filter(|resource| !is_chosen(resource)).cloned().collect::<BTreeSet<_>>();
        steps.retain(|step| step.resources.iter().any(is_chosen) && (!step.is_removal() || step.needs.is_disjoint(&outside)));
        let refused = steps.iter().flat_map(|step| {
            let subject = step.resources.iter().find(|resource| is_chosen(resource)).unwrap_or_else(|| step.resources.first());
            let missing = step.resources.iter().chain(&step.needs).filter(|resource| outside.contains(resource));
            missing.map(move |needed| Conflict { resource: subject.clone(), reason: ConflictReason::Unselected(needed.clone()) })
        });
        reject_conflicts(refused.collect())?;
        Ok(Self { steps, provisions })
    }

    fn split_removals(self) -> (Self, Vec<Step>) {
        let needed = self.steps.iter().filter(|step| !step.is_removal()).flat_map(|step| step.needs.iter().cloned()).collect::<BTreeSet<_>>();
        let (steps, removals) = self.steps.into_iter().partition(|step| !step.is_removal() || step.provides(&needed));
        (Self { steps, ..self }, removals)
    }

    pub fn without_removals(self) -> Self { self.split_removals().0 }

    pub fn removals(self) -> Self {
        let (changing, mut steps) = self.split_removals();
        let pending = changing.with_provisions().flat_map(|step| step.resources.iter().cloned()).collect::<BTreeSet<_>>();
        steps.retain(|step| step.needs.is_disjoint(&pending));
        Self { steps, .. }
    }

    pub fn separate(self) -> Vec<Self> {
        let Self { steps, provisions } = self;
        let (mut parts, mut touched) = (UnionFind::new(steps.len()), BTreeMap::new());
        for (position, step) in steps.iter().enumerate() {
            let awaited = step.needs.iter().filter(|need| need.container().is_some());
            step.resources.iter().chain(awaited).filter_map(|resource| touched.insert(resource, position)).for_each(|earlier| _ = parts.union(earlier, position));
        }
        let labels = parts.into_labeling();
        let grouped = steps.into_iter().zip(labels).map(|(step, part)| (part, step)).into_group_map().into_iter().collect::<BTreeMap<_, _>>();
        grouped.into_values().map(|steps| Self { steps, provisions: provisions.clone() }).collect()
    }

    // --- [EXECUTION]

    pub async fn execute<E>(self, bound: NonZero<usize>, apply: impl AsyncFn(Step) -> Result<Vec<String>, NEVec<E>>) -> Applied<E> {
        let (mut waiting, mut running) = (self.with_provisions().cloned().collect::<Vec<_>>(), FuturesUnordered::new());
        let mut outstanding = waiting.iter().flat_map(|step| &step.resources).cloned().collect::<BTreeSet<_>>();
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

// --- [CONVERGENCE]

impl ProjectClient {
    pub async fn converge(&self, desired: &Desired) -> Result<BTreeMap<Resource, String>, DockerError> {
        self.settle_each(|replacement| replacement.stage != Stage::Kept && desired.specs().any(|spec| replacement.concerns(spec)), None).await?;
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
        let is_settled = step.is_unchanged() && step.needs.is_empty();
        for (transaction, handover) in &step.settles {
            self.settle_each(|replacement| replacement.id == *transaction, Some(*handover)).await.map_err(|failure| NEVec::new(E::from(failure)))?;
        }
        let changed = match step.change {
            Change::Pull(image) => self.acquire(&image, None).await.map(|image| image.id.to_string()),
            Change::CreateNetwork(request) => self.ensure_network(*request).await,
            Change::CreateVolume(request) => self.ensure_volume(*request).await.map(|volume| volume.name),
            Change::Install(members) => return self.replace(members, before_stop).await,
            Change::Keep { id, .. } if is_settled => Ok(id),
            Change::Keep { id, spec, adjustments } => return self.adjust(id, *spec, adjustments, before_stop).await,
            Change::RemoveContainer(container) => {
                let running = container.is_active().then(|| before_stop(slice::from_ref(&container)));
                OptionFuture::from(running).await.transpose().map_err(NEVec::new)?;
                let removing = async {
                    self.drain_and_stop(&container.id, Duration::MAX).await?;
                    self.stop_and_remove(&container.id).await
                };
                removing.await.map(|()| container.id)
            }
            Change::RemoveNetwork { name, id } => self.remove_network(&name, &id).await.map(|()| id),
            Change::RemoveVolume(volume) => self.remove_observed_volume(&volume).await.map(|()| volume.name),
        };
        changed.map(|id| vec![id]).map_err(|failure| NEVec::new(failure.into()))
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
                let former = ContainerSpec { keeps_predecessor: false, ..*former };
                let restored = self.replace(nev![Member { spec: former, predecessor: Some(id), reasons: vec![Difference::Files], .. }], before_stop).await;
                let mut failures = NEVec::new(E::from(failure));
                failures.extend(restored.err().into_iter().flatten());
                Err(failures)
            }
        }
    }
}

pub async fn at_once(_: &[Container]) -> Result<(), DockerError> { Ok(()) }
