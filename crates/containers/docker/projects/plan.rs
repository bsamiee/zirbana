use core::{num::NonZero, slice};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerUpdateBody, NetworkCreateRequest, VolumeCreateRequest};
use futures::{StreamExt, stream::FuturesUnordered};
use itertools::Itertools;
use nonempty_collections::{NEVec, NonEmptyIterator, nev};
use petgraph::algo::condensation;
use petgraph::data::{Element, FromElements};
use petgraph::graph::DiGraph;
use zirbana_registry::PinnedImage;

use self::planner::Planner;
use crate::client::Docker;
use crate::containers::{ContainerSpec, comparison::Difference, files::Edit};
use crate::errors::{Conflict, ConflictOwner, DockerError, reject_conflicts};
use crate::networks::Membership;
use crate::projects::replacement::{Handover, Member, Succession};
use crate::projects::{Observation, Project};

// --- [MODULES] -------------------------------------------------------------------------

mod conflicts;
mod planner;

// --- [VALUES] --------------------------------------------------------------------------

const BOUND: NonZero<usize> = NonZero::new(8).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Resource {
    #[display("container `{_0}`")]
    Container(String),
    #[display("image `{_0}`")]
    Image(String),
    #[display("network `{_0}`")]
    Network(String),
    #[display("the replacement of container `{_0}`")]
    Replacement(String),
    #[display("volume `{_0}`")]
    Volume(String),
}

impl Resource {
    #[must_use]
    pub fn name(&self) -> &str {
        let (Self::Container(name) | Self::Image(name) | Self::Network(name) | Self::Replacement(name) | Self::Volume(name)) = self;
        name
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Run {
    Start,
    Probe,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Pull(PinnedImage),
    CreateNetwork(Box<NetworkCreateRequest>),
    CreateVolume(Box<VolumeCreateRequest>),
    Install(NEVec<Member>),
    Keep { id: String, spec: Box<ContainerSpec>, update: Option<Box<ContainerUpdateBody>>, networks: Option<Membership>, files: Option<Edit>, run: Option<Run> },
    Settle { name: String, transactions: BTreeMap<String, Handover> },
    Remove { resource: Resource, id: String },
}

impl Change {
    #[must_use]
    pub fn resources(&self) -> NEVec<Resource> {
        match self {
            Self::Pull(image) => nev![Resource::Image(image.reference.whole())],
            Self::CreateNetwork(request) => nev![Resource::Network(request.name.clone())],
            Self::CreateVolume(request) => nev![Resource::Volume(request.name.clone().unwrap_or_default())],
            Self::Install(members) => members.nonempty_iter().map(|member| Resource::Container(member.spec.name.clone())).collect(),
            Self::Keep { spec, .. } => nev![Resource::Container(spec.name.clone())],
            Self::Settle { name, .. } => nev![Resource::Replacement(name.clone())],
            Self::Remove { resource, .. } => nev![resource.clone()],
        }
    }

    #[must_use]
    pub fn members(&self) -> &[Member] {
        match self {
            Self::Install(members) => members.as_ref().as_slice(),
            Self::Pull(_) | Self::CreateNetwork(_) | Self::CreateVolume(_) | Self::Keep { .. } | Self::Settle { .. } | Self::Remove { .. } => &[],
        }
    }

    fn specs(&self) -> impl Iterator<Item = &ContainerSpec> {
        let kept = match self {
            Self::Keep { spec, .. } => Some(spec.as_ref()),
            Self::Pull(_) | Self::CreateNetwork(_) | Self::CreateVolume(_) | Self::Install(_) | Self::Settle { .. } | Self::Remove { .. } => None,
        };
        self.members().iter().map(|member| &member.spec).chain(kept)
    }

    const fn is_provision(&self) -> bool { matches!(self, Self::Pull(_) | Self::CreateNetwork(_) | Self::CreateVolume(_)) }

    const fn is_removal(&self) -> bool { matches!(self, Self::Remove { .. }) }

    const fn is_idle(&self) -> bool { matches!(self, Self::Keep { update: None, networks: None, files: None, run: None, .. }) }

    fn joined(changes: impl IntoIterator<Item = Self>) -> Option<Self> {
        let members = changes.into_iter().flat_map(|change| match change {
            Self::Install(members) => members.into(),
            Self::Keep { id, spec, .. } => vec![Member { spec: *spec, predecessor: Some(id), reasons: vec![Difference::Dependency], .. }],
            Self::Pull(_) | Self::CreateNetwork(_) | Self::CreateVolume(_) | Self::Settle { .. } | Self::Remove { .. } => Vec::new(),
        });
        NEVec::try_from_vec(members.collect()).map(Self::Install)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub change: Change,
    pub needs: BTreeSet<Resource> = BTreeSet::new(),
}

impl Step {
    fn joined(steps: impl IntoIterator<Item = Self>) -> Option<Self> {
        let (changes, needs): (Vec<_>, Vec<_>) = steps.into_iter().map(|step| (step.change, step.needs)).unzip();
        let change = Change::joined(changes)?;
        let own = change.resources().into_iter().collect::<BTreeSet<_>>();
        Some(Self { change, needs: needs.into_iter().flatten().filter(|need| !own.contains(need)).collect() })
    }

    fn provides(&self, needs: &BTreeSet<Resource>) -> bool { self.change.resources().iter().any(|resource| needs.contains(resource)) }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    pub steps: Vec<Step>,
}

#[derive(Debug)]
pub struct Progress<E> {
    pub completed: BTreeMap<Resource, String>,
    pub failed: Vec<(Resource, E)>,
    pub withheld: BTreeMap<Resource, BTreeSet<Resource>>,
}

impl Plan {
    pub fn new(project: &Project, containers: &[ContainerSpec], sets: &[NEVec<ContainerSpec>], observed: &Observation) -> Result<Self, DockerError> {
        let sets = containers.iter().map(slice::from_ref).chain(sets.iter().map(|set| set.as_ref().as_slice())).collect();
        let current = observed.current();
        let planner = Planner::new(project, sets, observed, &current);
        reject_conflicts(planner.conflicts()?)?;
        let settlements = planner.settlements()?;
        let changing = planner.steps(&settlements)?;

        let mut releases = planner::releases(&settlements, &changing);
        let orphans = planner.orphans(&changing, &releases);
        releases.extend(orphans.iter().cloned());
        let waiting = planner::settling(&settlements).chain(changing).map(|step| Step { needs: &step.needs | &planner.occupants(&step.change, &releases), ..step });
        let steps = order_steps(waiting.collect()).into_iter().map(|step| planner.resolved(step)).collect::<Result<Vec<_>, _>>()?;

        let provisions = planner.provisions();
        let removing = orphans.into_iter().map(|(id, resource)| {
            let successors = steps.iter().filter(|step| step.needs.contains(&resource));
            let needs = successors.flat_map(|step| &step.needs).filter(|need| provisions.contains_key(*need)).cloned().collect();
            Step { change: Change::Remove { resource, id }, needs }
        });
        let mut ordered = removing.collect::<Vec<_>>();
        ordered.extend(steps);
        ordered.extend(planner.unused_networks(&releases));
        Ok(Self::include_prerequisites(&provisions.into_values().map(|change| Step { change, .. }).collect::<Vec<_>>(), ordered))
    }

    pub fn interrupted(&self) -> impl Iterator<Item = &ContainerSpec> {
        self.steps.iter().flat_map(|step| step.change.members()).filter(|member| member.succession == Succession::InTurn).map(|member| &member.spec)
    }

    fn include_prerequisites(provisions: &[Step], steps: Vec<Step>) -> Self {
        let needed = prerequisites(&steps);
        Self { steps: provisions.iter().filter(|provision| provision.provides(&needed)).cloned().chain(steps).collect() }
    }

    // --- [PARTS]

    pub fn select(self, chosen: impl Fn(&Resource) -> bool) -> Result<Self, DockerError> {
        let (provisions, mut steps): (Vec<_>, Vec<_>) = self.steps.into_iter().partition(|step| step.change.is_provision());
        let outside = steps.iter().flat_map(|step| step.change.resources()).filter(|resource| !chosen(resource)).collect::<BTreeSet<_>>();
        let is_possible = |step: &Step| !step.change.is_removal() || step.needs.is_disjoint(&outside);
        steps.retain(|step| step.change.resources().iter().any(&chosen) && is_possible(step));
        let refused = steps.iter().flat_map(|step| {
            let resources = step.change.resources();
            let subject = resources.iter().find(|resource| chosen(resource)).unwrap_or_else(|| resources.first()).name().to_owned();
            let missing = resources.into_iter().chain(step.needs.iter().cloned()).filter(|resource| outside.contains(resource));
            missing.map(move |resource| Conflict { name: subject.clone(), owner: ConflictOwner::Unselected(resource) })
        });
        reject_conflicts(refused.collect())?;
        Ok(Self::include_prerequisites(&provisions, steps))
    }

    fn split_removals(self) -> (Vec<Step>, Vec<Step>) {
        let needed = prerequisites(self.steps.iter().filter(|step| !step.change.is_removal()));
        self.steps.into_iter().partition(|step| !step.change.is_removal() || step.provides(&needed))
    }

    #[must_use]
    pub fn without_removals(self) -> Self { Self { steps: self.split_removals().0 } }

    #[must_use]
    pub fn removals(self) -> Self {
        let (changing, mut removals) = self.split_removals();
        let pending = changing.iter().flat_map(|step| step.change.resources()).collect::<BTreeSet<_>>();
        removals.retain(|step| step.needs.is_disjoint(&pending));
        Self { steps: removals }
    }

    #[must_use]
    pub fn separate<K: Ord>(self, owner: impl Fn(&Resource) -> Option<K>) -> Vec<(BTreeSet<K>, Self)> {
        let (provisions, steps): (Vec<_>, Vec<_>) = self.steps.into_iter().partition(|step| step.change.is_provision());
        let provided = provisions.iter().flat_map(|step| step.change.resources()).collect::<BTreeSet<_>>();
        let parts = steps.into_iter().fold(Vec::<(BTreeSet<_>, BTreeSet<_>, Vec<_>)>::new(), |parts, step| {
            let resources = step.change.resources();
            let owners = resources.iter().filter_map(&owner).collect::<BTreeSet<_>>();
            let touched = step.needs.iter().filter(|need| !provided.contains(*need)).cloned().chain(resources).collect::<BTreeSet<_>>();
            let (joined, apart): (Vec<_>, Vec<_>) = parts.into_iter().partition(|(known, reached, _)| !(known.is_disjoint(&owners) && reached.is_disjoint(&touched)));
            let whole = joined.into_iter().chain([(owners, touched, vec![step])]).reduce(|(mut owners, mut touched, mut steps), (others, reached, next)| {
                owners.extend(others);
                touched.extend(reached);
                steps.extend(next);
                (owners, touched, steps)
            });
            apart.into_iter().chain(whole).collect()
        });
        parts.into_iter().map(|(owners, _, part)| (owners, Self::include_prerequisites(&provisions, part))).collect()
    }

    // --- [EXECUTION]

    pub async fn execute<E>(self, bound: NonZero<usize>, apply: impl AsyncFn(Change) -> Result<Vec<String>, NEVec<E>>) -> Progress<E> {
        let mut outstanding = self.steps.iter().flat_map(|step| step.change.resources()).collect::<BTreeSet<_>>();
        let (mut waiting, mut running) = (self.steps, FuturesUnordered::new());
        let (mut completed, mut failed, mut withheld) = (BTreeMap::new(), Vec::new(), BTreeMap::new());
        loop {
            let free = bound.get().saturating_sub(running.len());
            let ready = waiting.extract_if(.., |step| step.needs.is_disjoint(&outstanding)).take(free);
            running.extend(ready.map(async |Step { change, .. }| (change.resources(), apply(change).await)));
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
        withheld.extend(waiting.iter().flat_map(|step| step.change.resources().into_iter().map(|resource| (resource, &step.needs & &outstanding))));
        withheld.iter().for_each(|(resource, needs)| tracing::warn!(%resource, needs = needs.iter().join(", "), "left as it was, as a change it needs failed"));
        Progress { completed, failed, withheld }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ORDER]

fn prerequisites<'step>(steps: impl IntoIterator<Item = &'step Step>) -> BTreeSet<Resource> { steps.into_iter().flat_map(|step| step.needs.iter().cloned()).collect() }

fn order_steps(steps: Vec<Step>) -> Vec<Step> {
    let producers = steps.iter().enumerate().flat_map(|(position, step)| step.change.resources().into_iter().map(move |resource| (resource, position))).collect::<BTreeMap<_, _>>();
    let waits = steps.iter().enumerate().flat_map(|(target, step)| {
        let needed = step.needs.iter().filter_map(|need| producers.get(need).copied());
        needed.map(move |source| Element::Edge { source, target, weight: () })
    });
    let waits = waits.collect::<Vec<_>>();
    let graph = DiGraph::<Step, ()>::from_elements(steps.into_iter().map(|weight| Element::Node { weight }).chain(waits));
    let (components, _) = condensation(graph, false).into_nodes_edges();
    let joined = components.into_iter().rev().filter_map(|component| match <[Step; 1]>::try_from(component.weight) {
        Ok([step]) => Some(step),
        Err(waiting) => Step::joined(waiting),
    });
    joined.collect()
}

// --- [CONVERGENCE]

impl Docker {
    pub async fn converge(&self, spec: &ContainerSpec) -> Result<String, NEVec<DockerError>> {
        let observed = Observation { retain_others: true, ..Box::pin(self.observe_project(&spec.project, BOUND)).await? };
        self.converge_from(spec, &observed).await
    }

    pub async fn converge_from(&self, spec: &ContainerSpec, observed: &Observation) -> Result<String, NEVec<DockerError>> {
        let plan = Plan::new(&spec.project, slice::from_ref(spec), &[], observed)?;
        let mut applied = Box::pin(self.apply_plan(&spec.project, plan, BOUND)).await?;
        Ok(applied.remove(&Resource::Container(spec.name.clone())).ok_or_else(|| DockerError::missing(&spec.name))?)
    }

    pub async fn apply_plan(&self, project: &Project, plan: Plan, bound: NonZero<usize>) -> Result<BTreeMap<Resource, String>, NEVec<DockerError>> {
        let Progress { completed, failed, .. } = self.advance_plan(project, plan, bound).await;
        NEVec::try_from_vec(failed.into_iter().map(|(_, failure)| failure).collect()).map_or(Ok(completed), Err)
    }

    pub async fn advance_plan(&self, project: &Project, plan: Plan, bound: NonZero<usize>) -> Progress<DockerError> {
        match self.abandoned_finished(project).await {
            Ok(()) => plan.execute(bound, async |change| Box::pin(self.apply(project, change)).await).await,
            Err(failure) => {
                let blocked = Resource::Replacement(project.to_string());
                let resources = plan.steps.iter().flat_map(|step| step.change.resources());
                let withheld = resources.map(|resource| (resource, BTreeSet::from([blocked.clone()]))).collect();
                Progress { completed: BTreeMap::new(), failed: vec![(blocked, failure)], withheld }
            }
        }
    }

    async fn apply(&self, project: &Project, change: Change) -> Result<Vec<String>, NEVec<DockerError>> {
        match change {
            Change::Pull(image) => Ok(vec![self.acquire(&image, None).await?.id.to_string()]),
            Change::CreateNetwork(request) => {
                let (docker, namespace) = (self.clone(), project.namespace.clone());
                Ok(vec![self.finishing(Box::pin(async move { docker.ensure_network(&namespace, *request).await })).await?])
            }
            Change::CreateVolume(request) => Ok(vec![self.ensure_volume(&project.namespace, *request).await?.name]),
            Change::Install(members) => self.replace(members).await,
            Change::Keep { id, spec, update, networks, files, run } => {
                if let Some(limits) = update {
                    self.api().update_container(&id, *limits).await.map_err(DockerError::operation("update", &spec.name))?;
                }
                if let Some(membership) = networks {
                    self.change_networks(&id, &membership).await?;
                }
                if let Some(edit) = files {
                    self.edit(&spec, &id, edit).await?;
                }
                match run {
                    Some(Run::Start) => {
                        self.upload(&id, &spec.uploads).await?;
                        self.start(&spec, &id).await?;
                    }
                    Some(Run::Probe) => self.wait_ready(&spec, &id).await?,
                    None => (),
                }
                Ok(vec![id])
            }
            Change::Settle { name, transactions } => self.settle_planned(project, &transactions).await.map(|()| vec![name]),
            Change::Remove { resource, id } => {
                match resource {
                    Resource::Network(name) => self.remove_network(&name, &id).await?,
                    Resource::Container(_) | Resource::Image(_) | Resource::Replacement(_) | Resource::Volume(_) => self.stop_and_remove(&id).await?,
                }
                Ok(vec![id])
            }
        }
    }
}
