use core::{fmt, num::NonZero, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerUpdateBody, NetworkCreateRequest, Volume, VolumeCreateRequest};
use futures::{StreamExt, future::OptionFuture, stream::FuturesUnordered};
use itertools::{Either, Itertools};
use nonempty_collections::{NEVec, NonEmptyIterator, nev};
use petgraph::algo::condensation;
use petgraph::data::{Element, FromElements};
use petgraph::graph::DiGraph;
use zirbana_registry::PinnedImage;

use self::planner::Planner;
use crate::client::Docker;
use crate::containers::files::{Edit, EditError};
use crate::containers::{Container, comparison::Difference, specification::ContainerSpec, succession::Order};
use crate::errors::{DockerError, reject_conflicts};
use crate::networks::Membership;
use crate::ownership::{Conflict, ConflictOwner, Project, Resource};
use crate::projects::Observation;
use crate::projects::replacement::{Handover, Member, raised};

// --- [MODULES] -------------------------------------------------------------------------

mod conflicts;
mod planner;

// --- [VALUES] --------------------------------------------------------------------------

const BOUND: NonZero<usize> = NonZero::new(8).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Policy {
    pub serving: BTreeSet<String> = BTreeSet::new(),
    pub ready: BTreeSet<String> = BTreeSet::new(),
    pub restarting: BTreeSet<String> = BTreeSet::new(),
    pub removed_volumes: BTreeSet<String> = BTreeSet::new(),
    pub home: Option<String> = None,
    pub keeps_undeclared: bool = false,
    pub admits_foreign_endpoints: bool = false,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Run {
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

#[derive(Debug, Clone, PartialEq)]
pub enum Removal {
    Container(Box<Container>),
    Network { name: String, id: String },
    Volume(Box<Volume>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Pull(PinnedImage),
    CreateNetwork(Box<NetworkCreateRequest>),
    CreateVolume(Box<VolumeCreateRequest>),
    Install(NEVec<Member>),
    Keep { id: String, spec: Box<ContainerSpec>, update: Option<Box<ContainerUpdateBody>>, networks: Option<Membership>, files: Option<Edit>, run: Option<Run>, interruption: Interruption },
    Settle { name: String, transactions: BTreeMap<String, Handover>, interruption: Interruption },
    Remove(Removal),
}

impl fmt::Display for Change {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let named = self.resources().into_iter().format(", ");
        match self {
            Self::Pull(_) => write!(out, "pull {named}"),
            Self::CreateNetwork(_) | Self::CreateVolume(_) => write!(out, "create {named}"),
            Self::Install(members) => {
                let installed = members.iter().format_with(", ", |Member { spec, predecessor, reasons, .. }, write| match predecessor {
                    None => write(&format_args!("create container `{}`", spec.name)),
                    Some(_) => write(&format_args!("replace container `{}` ({})", spec.name, reasons.iter().format(", "))),
                });
                write!(out, "{installed}")
            }
            Self::Keep { .. } if self.is_idle() => write!(out, "leave {named} as it is"),
            Self::Keep { update, networks, files, run, .. } => {
                let settings = [update.as_ref().map(|_| "change its limits"), networks.as_ref().map(|_| "change its networks"), files.as_ref().map(|_| "change its files")];
                write!(out, "{named}: {}", settings.into_iter().flatten().map(Either::Left).chain(run.map(Either::Right)).format(", "))
            }
            Self::Settle { .. } => write!(out, "settle {named}"),
            Self::Remove(_) => write!(out, "remove {named}"),
        }
    }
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
            Self::Remove(Removal::Container(container)) => nev![Resource::Container(container.name.clone())],
            Self::Remove(Removal::Network { name, .. }) => nev![Resource::Network(name.clone())],
            Self::Remove(Removal::Volume(volume)) => nev![Resource::Volume(volume.name.clone())],
        }
    }

    #[must_use]
    pub fn interruption(&self) -> Interruption {
        match self {
            Self::Install(members) => members.iter().map(Member::interruption).max().unwrap_or_default(),
            Self::Keep { interruption, .. } | Self::Settle { interruption, .. } => *interruption,
            Self::Remove(Removal::Container(container)) if container.is_active() => Interruption::Service,
            Self::Remove(_) | Self::Pull(_) | Self::CreateNetwork(_) | Self::CreateVolume(_) => Interruption::None,
        }
    }

    #[must_use]
    pub fn members(&self) -> &[Member] {
        match self {
            Self::Install(members) => members.as_ref().as_slice(),
            Self::Pull(_) | Self::CreateNetwork(_) | Self::CreateVolume(_) | Self::Keep { .. } | Self::Settle { .. } | Self::Remove(_) => &[],
        }
    }

    fn specs(&self) -> impl Iterator<Item = &ContainerSpec> {
        let kept = match self {
            Self::Keep { spec, .. } => Some(spec.as_ref()),
            Self::Pull(_) | Self::CreateNetwork(_) | Self::CreateVolume(_) | Self::Install(_) | Self::Settle { .. } | Self::Remove(_) => None,
        };
        self.members().iter().map(|member| &member.spec).chain(kept)
    }

    const fn is_provision(&self) -> bool { matches!(self, Self::Pull(_) | Self::CreateNetwork(_) | Self::CreateVolume(_)) }

    const fn is_removal(&self) -> bool { matches!(self, Self::Remove(_)) }

    const fn is_idle(&self) -> bool { matches!(self, Self::Keep { update: None, networks: None, files: None, run: None, .. }) }

    fn joined(changes: impl IntoIterator<Item = Self>) -> Option<Self> {
        let members = changes.into_iter().flat_map(|change| match change {
            Self::Install(members) => members.into(),
            Self::Keep { id, spec, .. } => vec![Member { spec: *spec, predecessor: Some(id), reasons: vec![Difference::Dependency], .. }],
            Self::Pull(_) | Self::CreateNetwork(_) | Self::CreateVolume(_) | Self::Settle { .. } | Self::Remove(_) => Vec::new(),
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

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub project: Project,
    pub steps: Vec<Step> = Vec::new(),
}

#[derive(Debug)]
pub struct Applied<E> {
    pub completed: BTreeMap<Resource, String>,
    pub failed: Vec<(Resource, E)>,
    pub withheld: BTreeMap<Resource, BTreeSet<Resource>>,
}

impl Plan {
    pub fn new(containers: &[ContainerSpec], sets: &[NEVec<ContainerSpec>], observed: &Observation, policy: &Policy) -> Result<Self, DockerError> {
        let sets = containers.iter().map(slice::from_ref).chain(sets.iter().map(|set| set.as_ref().as_slice())).collect();
        let planner = Planner::new(sets, observed, policy);
        reject_conflicts(planner.conflicts()?)?;
        let settlements = planner.settlements()?;
        let changing = planner.steps(&settlements)?;

        let mut releases = planner::releases(&settlements, &changing).collect::<BTreeMap<_, _>>();
        let orphans = planner.orphans(&changing, &releases);
        releases.extend(orphans.iter().map(|container| (container.id.clone(), Resource::Container(container.name.clone()))));
        let moves = planner::moves(&changing);
        let waiting = planner.settling(&settlements).chain(changing).map(|step| Step { needs: &step.needs | &planner.occupants(&step.change, &releases, &moves), ..step });
        let steps = order_steps(waiting.collect()).into_iter().map(|step| planner.resolved(step)).collect::<Result<Vec<_>, _>>()?;

        let provisions = planner.provisions();
        let is_arriving = |step: &&Step| step.change.members().iter().any(|member| member.predecessor.is_none());
        let arriving = steps.iter().filter(is_arriving).map(|step| step.change.resources().first().clone()).collect::<BTreeSet<_>>();
        let (blocking, superseded): (Vec<_>, Vec<_>) = orphans.into_iter().partition_map(|container| {
            let (resource, change) = (Resource::Container(container.name.clone()), Change::Remove(Removal::Container(Box::new(container.clone()))));
            let blocked = steps.iter().filter(|step| step.needs.contains(&resource)).collect::<Vec<_>>();
            match blocked.as_slice() {
                [] => Either::Right(Step { change, needs: arriving.clone() }),
                blocked => Either::Left(Step { change, needs: blocked.iter().flat_map(|step| &step.needs).filter(|need| provisions.contains_key(*need)).cloned().collect() }),
            }
        });
        let leftovers = planner.leftovers(&steps, &releases)?;
        let ordered = blocking.into_iter().chain(steps).chain(superseded).chain(leftovers).collect();
        let provisions = provisions.into_values().map(|change| Step { change, .. }).collect::<Vec<_>>();
        Ok(Self { project: observed.project.clone(), steps: with_prerequisites(&provisions, ordered) })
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
        Ok(Self { steps: with_prerequisites(&provisions, steps), ..self })
    }

    fn split_removals(self) -> (Self, Vec<Step>) {
        let needed = prerequisites(self.steps.iter().filter(|step| !step.change.is_removal()));
        let (changing, removals) = self.steps.into_iter().partition(|step| !step.change.is_removal() || step.provides(&needed));
        (Self { steps: changing, ..self }, removals)
    }

    #[must_use]
    pub fn without_removals(self) -> Self { self.split_removals().0 }

    #[must_use]
    pub fn removals(self) -> Self {
        let (changing, mut removals) = self.split_removals();
        let pending = changing.steps.iter().flat_map(|step| step.change.resources()).collect::<BTreeSet<_>>();
        removals.retain(|step| step.needs.is_disjoint(&pending));
        Self { steps: removals, ..changing }
    }

    #[must_use]
    pub fn separate<K: Ord>(self, owner: impl Fn(&Resource) -> Option<K>) -> Vec<(BTreeSet<K>, Self)> {
        let Self { project, steps } = self;
        let (provisions, steps): (Vec<_>, Vec<_>) = steps.into_iter().partition(|step| step.change.is_provision());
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
        parts.into_iter().map(|(owners, _, part)| (owners, Self { project: project.clone(), steps: with_prerequisites(&provisions, part) })).collect()
    }

    // --- [EXECUTION]

    pub async fn execute<E>(self, bound: NonZero<usize>, apply: impl AsyncFn(Change) -> Result<Vec<String>, NEVec<E>>) -> Applied<E> {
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
        Applied { completed, failed, withheld }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ORDER]

impl Member {
    #[must_use]
    pub const fn interruption(&self) -> Interruption {
        match self.order {
            None => Interruption::None,
            Some(Order::StartFirst) => Interruption::Connections,
            Some(Order::StopFirst) => Interruption::Service,
        }
    }
}

fn prerequisites<'step>(steps: impl IntoIterator<Item = &'step Step>) -> BTreeSet<Resource> { steps.into_iter().flat_map(|step| step.needs.iter().cloned()).collect() }

fn with_prerequisites(provisions: &[Step], steps: Vec<Step>) -> Vec<Step> {
    let needed = prerequisites(&steps);
    provisions.iter().filter(|provision| provision.provides(&needed)).cloned().chain(steps).collect()
}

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
        let observed = Box::pin(self.observe_project(&spec.project, BOUND)).await?;
        self.converge_from(spec, &observed, &Policy { keeps_undeclared: true, .. }).await
    }

    pub async fn converge_from(&self, spec: &ContainerSpec, observed: &Observation, policy: &Policy) -> Result<String, NEVec<DockerError>> {
        let plan = Plan::new(slice::from_ref(spec), &[], observed, policy)?;
        let mut applied = Box::pin(self.apply_plan(plan, BOUND)).await?;
        Ok(applied.remove(&Resource::Container(spec.name.clone())).ok_or_else(|| DockerError::missing(&spec.name))?)
    }

    pub async fn apply_plan(&self, plan: Plan, bound: NonZero<usize>) -> Result<BTreeMap<Resource, String>, NEVec<DockerError>> {
        let Applied { completed, failed, .. } = self.advance_plan(plan, bound, async |_: &[Container]| Ok::<_, DockerError>(())).await;
        NEVec::try_from_vec(failed.into_iter().map(|(_, failure)| failure).collect()).map_or(Ok(completed), Err)
    }

    pub async fn advance_plan<E: From<DockerError>>(&self, plan: Plan, bound: NonZero<usize>, before_stop: impl AsyncFn(&[Container]) -> Result<(), E>) -> Applied<E> {
        self.abandoned().await;
        let project = plan.project.clone();
        plan.execute(bound, async |change| Box::pin(self.apply(&project, change, &before_stop)).await).await
    }

    async fn apply<E: From<DockerError>>(&self, project: &Project, change: Change, before_stop: &impl AsyncFn(&[Container]) -> Result<(), E>) -> Result<Vec<String>, NEVec<E>> {
        match change {
            Change::Pull(image) => single(self.acquire(&image, None).await.map(|image| image.id.to_string())),
            Change::CreateNetwork(request) => {
                let (docker, namespace) = (self.clone(), project.namespace.clone());
                single(self.finishing(Box::pin(async move { docker.ensure_network(&namespace, *request).await })).await)
            }
            Change::CreateVolume(request) => single(self.ensure_volume(&project.namespace, *request).await.map(|volume| volume.name)),
            Change::Install(members) => self.replace(members, before_stop).await,
            Change::Keep { id, spec, update, networks, files, run, .. } => {
                let adjusting = async {
                    OptionFuture::from(update.map(|limits| self.update(&id, *limits))).await.transpose()?;
                    OptionFuture::from(networks.as_ref().map(|membership| self.change_networks(&spec.project.namespace, &id, membership))).await.transpose()?;
                    OptionFuture::from(files.map(|edit| self.edit(&spec, &id, edit))).await.transpose()?;
                    match run {
                        Some(Run::Start) => {
                            self.upload(&id, &spec.uploads).await?;
                            self.start(&spec, &id).await?;
                        }
                        Some(Run::Probe) => self.wait_ready(&spec, &id).await?,
                        None => (),
                    }
                    Ok::<_, EditError>(())
                };
                match adjusting.await {
                    Ok(()) => Ok(vec![id]),
                    Err(EditError::Undone(DockerError::PortAllocated { port, .. })) if !spec.states_port(port) =>
                        self.replace(nev![Member { spec: *spec, predecessor: Some(id), .. }], before_stop).await,
                    Err(EditError::Undone(failure)) => Err(NEVec::new(failure.into())),
                    Err(EditError::Stranded { failure, former }) => {
                        let member = Member { spec: *former, predecessor: Some(id), reasons: vec![Difference::Files], .. };
                        let restored = self.replace(nev![member], before_stop).await;
                        let mut failures = NEVec::new(E::from(failure));
                        failures.extend(restored.err().into_iter().flatten());
                        Err(failures)
                    }
                }
            }
            Change::Settle { name, transactions, .. } => self.settle_planned(project, &transactions).await.map(|()| vec![name]).map_err(raised),
            Change::Remove(Removal::Container(container)) => {
                let running = Some(&*container).filter(|container| container.is_active());
                OptionFuture::from(running.map(|container| before_stop(slice::from_ref(container)))).await.transpose().map_err(NEVec::new)?;
                let removing = async {
                    self.drain_and_stop(project, &container.id, Duration::MAX).await?;
                    self.stop_and_remove(&container.id).await
                };
                single(removing.await.map(|()| container.id.clone()))
            }
            Change::Remove(Removal::Network { name, id }) => single(self.remove_network(&name, &id).await.map(|()| id)),
            Change::Remove(Removal::Volume(volume)) => single(self.remove_observed_volume(&volume).await.map(|()| volume.name.clone())),
        }
    }
}

fn single<E: From<DockerError>>(applied: Result<String, DockerError>) -> Result<Vec<String>, NEVec<E>> { applied.map(|id| vec![id]).map_err(|failure| NEVec::new(failure.into())) }
