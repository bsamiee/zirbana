use core::{iter, num::NonZero, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, ContainerStateStatusEnum, ContainerUpdateBody, HealthStatusEnum, Network, NetworkCreateRequest, VolumeCreateRequest};
use futures::{StreamExt, stream::FuturesUnordered};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{NEVec, NonEmptyIterator, nev};
use petgraph::algo::condensation;
use petgraph::data::{Element, FromElements};
use petgraph::graph::DiGraph;
use zirbana_registry::PinnedImage;

use crate::client::Docker;
use crate::containers::comparison::{Comparison, Difference};
use crate::containers::health::Check;
use crate::containers::{ContainerSpec, has_restarted, id_of, instant, is_active, is_completed, is_running, labels, name_of};
use crate::errors::{Conflict, ConflictOwner, DockerError, reject_conflicts};
use crate::networks;
use crate::projects::replacement::{Handover, Member, NamedContainer, Occupancy, Phase, Retention, Transaction, inherit_storage};
use crate::projects::{Label, Observation, Project};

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
    Keep { id: String, spec: Box<ContainerSpec>, update: Option<Box<ContainerUpdateBody>>, run: Option<Run> },
    Settle { name: String, transactions: BTreeMap<String, Handover> },
    Remove { resource: Resource, id: String },
}

impl Change {
    #[must_use]
    pub fn resources(&self) -> NEVec<Resource> {
        match self {
            Self::Pull(image) => nev![Resource::Image(image.reference.clone())],
            Self::CreateNetwork(request) => nev![Resource::Network(request.name.clone())],
            Self::CreateVolume(request) => nev![Resource::Volume(request.name.clone().unwrap_or_default())],
            Self::Install(members) => members.nonempty_iter().map(|member| Resource::Container(member.spec.name.clone())).collect(),
            Self::Keep { spec, .. } => nev![Resource::Container(spec.name.clone())],
            Self::Settle { name, .. } => nev![Resource::Replacement(name.clone())],
            Self::Remove { resource, .. } => nev![resource.clone()],
        }
    }

    const fn is_provision(&self) -> bool { matches!(self, Self::Pull(_) | Self::CreateNetwork(_) | Self::CreateVolume(_)) }

    const fn is_removal(&self) -> bool { matches!(self, Self::Remove { .. }) }

    fn into_members(self) -> Vec<Member> {
        match self {
            Self::Install(members) => members.into(),
            Self::Keep { id, spec, .. } => vec![Member { spec: *spec, predecessor: Some(id), reasons: vec![Difference::Dependency] }],
            _ => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub change: Change,
    pub needs: BTreeSet<Resource> = BTreeSet::new(),
}

impl Step {
    fn joined(steps: impl IntoIterator<Item = Self>) -> Option<Self> {
        let (members, needs): (Vec<_>, Vec<_>) = steps.into_iter().map(|step| (step.change.into_members(), step.needs)).unzip();
        let change = Change::Install(NEVec::try_from_vec(members.into_iter().flatten().collect())?);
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

struct Planner<'plan> {
    project: &'plan Project,
    observed: &'plan Observation,
    sets: Vec<&'plan [ContainerSpec]>,
    specs: Vec<&'plan ContainerSpec>,
    requests: BTreeMap<String, NetworkCreateRequest>,
    networks: BTreeMap<&'plan str, &'plan Network>,
    foreign: BTreeMap<&'plan str, &'plan Network>,
    ours: BTreeMap<&'plan str, &'plan ContainerInspectResponse>,
    known: BTreeSet<&'plan str>,
    transactions: Vec<Transaction>,
}

impl<'plan> Planner<'plan> {
    fn new(project: &'plan Project, sets: Vec<&'plan [ContainerSpec]>, observed: &'plan Observation) -> Self {
        let specs = sets.iter().copied().flatten().collect::<Vec<_>>();
        let mut homes = iter::once(project).chain(specs.iter().map(|spec| &spec.project)).filter_map(|owned| Some(owned.owner.as_ref()?.home.as_str()));
        let home = observed.home.as_deref().or_else(|| homes.next());
        let covers = |labels: Option<&HashMap<String, String>>| {
            let held = project.namespace.value(labels, Label::Home);
            project.owns(labels) && (held.is_none() || held == home || home.is_none() && specs.is_empty())
        };
        let (networks, foreign) = observed.networks.iter().filter_map(|held| Some((held.name.as_deref()?, held))).partition(|(_, held)| covers(held.labels.as_ref()));
        let managed = |labels| covers(labels) && project.namespace.value(labels, Label::Invocation).is_none();
        let ours = observed.containers.iter().filter(|held| managed(labels(held))).filter_map(|held| Some((name_of(held)?, held))).collect::<BTreeMap<_, _>>();
        let endpoints = observed.helpers.iter().chain(&observed.invocations).map(String::as_str);
        let known = named(observed).filter(|held| managed(held.labels)).filter_map(|held| held.id).chain(endpoints).collect();
        let mut transactions = Transaction::read(project, ours.values().copied().filter_map(NamedContainer::inspected));
        transactions.retain(|transaction| specs.iter().any(|spec| spec.names().any(|name| transaction.concerns(name))));
        let requests = networks::requested(project, specs.iter().copied());
        Self { project, observed, sets, specs, requests, networks, foreign, ours, known, transactions }
    }

    // --- [CONFLICTS]

    fn conflicts(&self) -> Result<Vec<Conflict>, DockerError> {
        let differing = self.differing_networks()?;
        Ok(self.taken_names().chain(differing).chain(self.foreign_endpoints()).chain(self.foreign_networks()).chain(self.taken_volumes()).collect())
    }

    fn taken_names(&self) -> impl Iterator<Item = Conflict> {
        let conflict = |spec: &ContainerSpec, held: &NamedContainer<'_>| {
            let managers = [spec.body.labels.as_ref(), held.labels].map(|labels| self.project.namespace.value(labels, Label::Manager));
            let foreign = || ConflictOwner::Container(held.id.map(str::to_owned));
            let is_command = self.project.namespace.value(held.labels, Label::Invocation).is_some();
            spec.project.conflict(held.labels, foreign()).or_else(|| (is_command || !managers.iter().all_equal()).then(foreign))
        };
        let taken = named(self.observed).filter_map(|held| Some((held.name, self.specs.iter().filter(|spec| spec.names().any(|name| name == held.name)).find_map(|spec| conflict(spec, &held))?)));
        taken.collect::<BTreeMap<_, _>>().into_iter().map(|(name, owner)| Conflict { name: name.to_owned(), owner })
    }

    fn differing_networks(&self) -> Result<Vec<Conflict>, DockerError> {
        let requested = self.observed.networks.iter().filter_map(|held| Some((self.requests.get(held.name.as_ref()?)?, held)));
        let compared = requested.map(|(request, held)| {
            let owner = networks::conflict(&self.project.namespace, request, held)?;
            Ok(owner.map(|owner| Conflict { name: request.name.clone(), owner }))
        });
        compared.filter_map(Result::transpose).collect()
    }

    fn foreign_endpoints(&self) -> impl Iterator<Item = Conflict> {
        let joined = self.requests.keys().filter_map(move |name| {
            let network = self.networks.get(name.as_str())?.id.as_ref()?;
            Some((name, network, self.observed.network_members.get(network)?))
        });
        joined.flat_map(move |(name, network, members)| {
            let foreign = members.iter().filter(move |id| {
                !self.known.contains(id.as_str())
                    && !self.observed.listed.iter().any(|held| {
                        held.id.as_ref() == Some(*id)
                            && self.project.network_peer(held)
                            && held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()?.get(name)?.network_id.as_ref()) == Some(network)
                    })
            });
            foreign.map(move |id| Conflict { name: name.clone(), owner: ConflictOwner::ForeignEndpoint(id.clone()) })
        })
    }

    fn foreign_networks(&self) -> impl Iterator<Item = Conflict> {
        let standing = self.specs.iter().filter(|spec| !spec.allow_extra_networks).filter_map(move |spec| spec.names().find_map(|name| self.ours.get_key_value(name.as_str())));
        standing.flat_map(move |(container, held)| {
            let mode = held.host_config.as_ref().and_then(|host| host.network_mode.as_ref());
            let attached = held.network_settings.iter().flat_map(|settings| settings.networks.iter().flat_map(HashMap::keys));
            let foreign = attached.filter(move |network| Some(*network) != mode && !self.requests.contains_key(*network) && self.foreign.contains_key(network.as_str()));
            foreign.map(move |network| Conflict { name: network.clone(), owner: ConflictOwner::ForeignNetwork { container: (*container).to_owned() } })
        })
    }

    fn taken_volumes(&self) -> impl Iterator<Item = Conflict> {
        let taken = self.specs.iter().flat_map(|spec| spec.volumes().map(move |volume| (volume, spec))).filter_map(|(volume, spec)| {
            let held = self.observed.volumes.iter().find(|held| held.name == volume)?;
            Some((volume, spec.project.conflict(Some(&held.labels), ConflictOwner::Volume)?))
        });
        taken.unique_by(|(volume, _)| *volume).map(|(volume, owner)| Conflict { name: volume.to_owned(), owner })
    }

    // --- [REPLACEMENTS]

    fn handover(&self, transaction: &Transaction) -> Result<Option<Handover>, DockerError> {
        let candidates = transaction.candidates().map(|record| self.ours.get(record.container_name.as_str()).copied()).collect::<Option<Vec<_>>>().unwrap_or_default();
        let all_are = |test: fn(&ContainerInspectResponse) -> bool| !candidates.is_empty() && candidates.iter().all(|held| test(held));
        match transaction.phase() {
            Phase::Preparing | Phase::Leaving(_) => Ok(Some(Handover::Resume)),
            Phase::Installed if all_are(|held| is_active(held) || status(held) == Some(ContainerStateStatusEnum::CREATED)) => Ok(Some(Handover::Resume)),
            Phase::Installed => Ok(Some(Handover::RollBack)),
            Phase::Kept => {
                let is_member = |spec: &ContainerSpec| spec.names().any(|name| transaction.concerns(name));
                let planned = self.sets.iter().filter(|set| set.iter().any(is_member)).map(|set| self.steps(set, &[])).flatten_ok();
                let is_replaced = |step: Step| matches!(step.change, Change::Install(members) if members.iter().any(|member| is_member(&member.spec)));
                let is_changed = planned.process_results(|mut steps| steps.any(is_replaced))?;
                let retention = self.specs.iter().filter(|spec| is_member(spec)).map(|spec| spec.retention).max().unwrap_or_default();
                let serves = all_are(|held| is_running(held) || is_completed(held));
                is_changed.then(|| transaction.superseded(&self.observed.serving, retention, serves)).transpose()
            }
        }
    }

    // --- [CONTAINERS]

    fn step(&self, spec: &ContainerSpec, settlements: &[(&Transaction, Handover)]) -> Result<Step, DockerError> {
        let settling = settlements.iter().filter(|(transaction, _)| spec.names().any(|name| transaction.concerns(name))).collect::<Vec<_>>();
        let named = |name: &String| {
            let is_recorded = settling.iter().flat_map(|(transaction, _)| &transaction.records).any(|record| record.container_name == *name);
            let standing = self.ours.get(name.as_str()).filter(|_| !is_recorded).map(|held| (*held, false));
            standing.or_else(|| {
                let holder = settling.iter().find_map(|(transaction, handover)| transaction.holder(name, *handover))?;
                Some((*self.ours.get(holder.container_name.as_str())?, holder.was_running()))
            })
        };
        let current = named(&spec.name);
        let change = match current.or_else(|| named(spec.replaces.as_ref()?)) {
            None => Change::Install(nev![Member { spec: spec.clone(), .. }]),
            Some((held, is_restored)) => {
                let id = id_of(held)?.to_owned();
                let Comparison { differences, update } = spec.compare(held)?;
                let additional = [
                    current.is_none().then_some(Difference::NAME),
                    (!networks::connected(spec, held, |name| self.networks.get(name)?.id.as_deref())).then_some(Difference::NETWORKS),
                    self.observed.pending_restart.contains(&id).then_some(Difference::PendingRestart),
                ];
                let reasons = differences.into_iter().chain(additional.into_iter().flatten()).collect::<Vec<_>>();
                if reasons.is_empty() {
                    let run = if is_restored { None } else { self.run(spec, held)? };
                    Change::Keep { id, spec: Box::new(spec.clone()), update: update.map(Box::new), run }
                } else {
                    Change::Install(nev![Member { spec: spec.clone(), predecessor: Some(id), reasons }])
                }
            }
        };
        let missing = matches!(change, Change::Install(_)).then(|| self.missing(spec)).into_iter().flatten().map(|provision| provision.resources().first().clone());
        let settled = settling.iter().map(|(transaction, _)| Resource::Replacement(transaction.name().to_owned()));
        let needs = settled.chain(missing).collect();
        Ok(Step { change, needs })
    }

    fn missing(&self, spec: &ContainerSpec) -> impl Iterator<Item = Change> {
        let networks = spec.networks().filter_map(move |(name, _)| self.requests.get(name)).filter(move |request| !self.networks.contains_key(request.name.as_str()));
        let volumes = spec.volumes().filter(move |volume| !spec.existing_volumes.contains(*volume) && !self.observed.volumes.iter().any(|held| held.name == *volume));
        let volumes = volumes.map(move |volume| {
            let labels = self.project.volume_labels(&spec.identity);
            Change::CreateVolume(Box::new(VolumeCreateRequest { name: Some(volume.to_owned()), labels: Some(labels), ..VolumeCreateRequest::default() }))
        });
        iter::once(Change::Pull(spec.image.clone())).chain(networks.map(|request| Change::CreateNetwork(Box::new(request.clone())))).chain(volumes)
    }

    fn run(&self, spec: &ContainerSpec, held: &ContainerInspectResponse) -> Result<Option<Run>, DockerError> {
        Ok(match status(held) {
            _ if !spec.started => None,
            Some(ContainerStateStatusEnum::CREATED | ContainerStateStatusEnum::STOPPED | ContainerStateStatusEnum::EXITED) => Some(Run::Start),
            Some(ContainerStateStatusEnum::RESTARTING | ContainerStateStatusEnum::PAUSED) => Some(Run::Probe),
            Some(ContainerStateStatusEnum::RUNNING) => {
                let network_probe = matches!(spec.probe.check, Some(Check::Tcp(_) | Check::Http { .. }));
                match held.state.as_ref().and_then(|state| state.health.as_ref()?.status).filter(|_| !network_probe) {
                    Some(HealthStatusEnum::HEALTHY) => None,
                    Some(HealthStatusEnum::STARTING | HealthStatusEnum::UNHEALTHY) => Some(Run::Probe),
                    _ => ((spec.probe.check.is_some() || spec.probe.port.is_some()) && !self.is_known_ready(spec, held)?).then_some(Run::Probe),
                }
            }
            _ => None,
        })
    }

    fn is_known_ready(&self, spec: &ContainerSpec, held: &ContainerInspectResponse) -> Result<bool, DockerError> {
        let Some(state) = held.state.as_ref().filter(|_| held.id.as_ref().is_some_and(|id| self.observed.ready.contains(id))) else { return Ok(false) };
        let is_past_starting = |at: Timestamp| Duration::try_from(self.observed.time.duration_since(at)).is_ok_and(|running| running > spec.probe.within);
        Ok(!has_restarted(held)? || instant("start of a container", state.started_at.as_deref())?.is_some_and(is_past_starting))
    }

    fn steps(&self, set: &[ContainerSpec], settlements: &[(&Transaction, Handover)]) -> Result<Vec<Step>, DockerError> {
        let mut steps = set.iter().map(|spec| self.step(spec, settlements)).collect::<Result<Vec<_>, _>>()?;
        let is_lasting = !set.iter().any(ContainerSpec::is_temporary);
        let first = steps.iter().position(|step| is_lasting && matches!(step.change, Change::Install(_)));
        let joined = first.and_then(|first| Step::joined(steps.drain(first..)));
        steps.extend(joined);
        let mut previous = None::<Resource>;
        for step in steps.iter_mut().filter(|step| !matches!(step.change, Change::Keep { run: None, .. })) {
            step.needs.extend(previous.replace(step.change.resources().first().clone()));
        }
        Ok(steps)
    }

    fn orphans(&self, releases: &BTreeMap<String, Resource>) -> Result<Vec<(String, Resource)>, DockerError> {
        let names = self.specs.iter().map(|spec| spec.name.as_str());
        let settled = names.chain(self.transactions.iter().flat_map(|transaction| &transaction.records).map(|record| record.container_name.as_str())).collect::<BTreeSet<_>>();
        let is_separate = |held: &ContainerInspectResponse| {
            let is_labelled = |label: Label| self.project.namespace.value(labels(held), label).is_some();
            held.id.as_ref().is_some_and(|id| self.observed.serving.contains(id)) || is_labelled(Label::Session) || is_labelled(Label::Manager)
        };
        let left = self.ours.iter().filter(|(name, held)| !(self.observed.retain_others || settled.contains(*name) || is_separate(held)));
        left.map(|(name, held)| Ok((id_of(held)?.to_owned(), Resource::Container((*name).to_owned())))).filter_ok(|(id, _)| !releases.contains_key(id)).collect()
    }

    // --- [RELEASES]

    fn occupants(&self, change: &Change, releases: &BTreeMap<String, Resource>) -> BTreeSet<Resource> {
        let starting = match change {
            Change::Install(members) => members.iter().map(|member| &member.spec).filter(|spec| spec.started).collect(),
            Change::Keep { spec, run: Some(Run::Start), .. } => vec![spec.as_ref()],
            _ => Vec::new(),
        };
        let entering = starting.into_iter().map(|spec| Occupancy::from(&spec.body)).collect::<Vec<_>>();
        let own = change.resources();
        let leaving = self.ours.values().filter(|held| held.state.is_none() || is_active(held)).filter_map(|held| Some((held, releases.get(held.id.as_ref()?)?)));
        leaving.filter(|(held, by)| own.iter().all(|resource| resource != *by) && entering.iter().any(|next| next.conflicts(held))).map(|(_, by)| by.clone()).collect()
    }

    fn unused_networks(&self, releases: &BTreeMap<String, Resource>) -> impl Iterator<Item = Step> {
        let unused = self.networks.iter().filter(move |(name, network)| !self.observed.retain_others && !self.requests.contains_key(**name) && self.project.matches(network.labels.as_ref()));
        unused.filter_map(move |(name, network)| {
            let id = network.id.as_ref()?;
            let needs = self.observed.network_members.get(id)?.iter().map(|member| releases.get(member).cloned()).collect::<Option<_>>()?;
            Some(Step { change: Change::Remove { resource: Resource::Network((*name).to_owned()), id: id.clone() }, needs })
        })
    }
}

impl Plan {
    pub fn new(project: &Project, containers: &[ContainerSpec], sets: &[NEVec<ContainerSpec>], observed: &Observation) -> Result<Self, DockerError> {
        let sets = containers.iter().map(slice::from_ref).chain(sets.iter().map(|set| set.as_ref().as_slice())).collect();
        let index = Planner::new(project, sets, observed);
        reject_conflicts(index.conflicts()?)?;
        let decided = index.transactions.iter().filter_map(|transaction| index.handover(transaction).map(|handover| Some((transaction, handover?))).transpose());
        let settlements = decided.collect::<Result<Vec<_>, _>>()?;
        let planned = index.sets.iter().map(|set| index.steps(set, &settlements)).flatten_ok().collect::<Result<Vec<_>, _>>()?;

        let settled = settlements.iter().flat_map(|(transaction, handover)| {
            let resource = Resource::Replacement(transaction.name().to_owned());
            transaction.released(*handover).map(move |id| (id.to_owned(), resource.clone()))
        });
        let installed = planned.iter().filter_map(|step| if let Change::Install(members) = &step.change { Some(members) } else { None });
        let replaced = installed.flat_map(|members| members.iter().filter_map(move |member| Some((member.predecessor.clone()?, Resource::Container(members.first().spec.name.clone())))));
        let mut releases = settled.chain(replaced).collect::<BTreeMap<_, _>>();
        let orphans = index.orphans(&releases)?;
        releases.extend(orphans.iter().cloned());

        let settling = settlements.iter().map(|(transaction, handover)| (transaction.name().to_owned(), (transaction.id.clone(), *handover))).into_grouping_map().collect::<BTreeMap<_, _>>();
        let settling = settling.into_iter().sorted_by(|(left, _), (right, _)| left.cmp(right)).map(|(name, transactions)| Step { change: Change::Settle { name, transactions }, .. });
        let waiting = settling.chain(planned).map(|step| Step { needs: &step.needs | &index.occupants(&step.change, &releases), ..step });
        let steps = order_steps(waiting.collect());
        let provisions = index.specs.iter().flat_map(|spec| index.missing(spec)).map(|change| (change.resources().first().clone(), change)).collect::<BTreeMap<_, _>>();
        let leaving = orphans.into_iter().map(|(id, resource)| {
            let successors = steps.iter().filter(|step| step.needs.contains(&resource));
            let needs = successors.flat_map(|step| &step.needs).filter(|need| provisions.contains_key(*need)).cloned().collect();
            Step { change: Change::Remove { resource, id }, needs }
        });
        let mut ordered = leaving.collect::<Vec<_>>();
        ordered.extend(steps);
        ordered.extend(index.unused_networks(&releases));
        let plan = Self::include_prerequisites(&provisions.into_values().map(|change| Step { change, .. }).collect::<Vec<_>>(), ordered);
        let refused = plan.replacements(observed).find(|(_, held, retention, overlaps)| !retention.permits(held, *overlaps));
        refused.map_or(Ok(()), |(spec, ..)| Err(DockerError::Unretainable { name: spec.name.clone() }))?;
        Ok(plan)
    }

    fn replacements<'plan>(&'plan self, observed: &'plan Observation) -> impl Iterator<Item = (&'plan ContainerSpec, &'plan ContainerInspectResponse, Retention, bool)> {
        let installed = self.steps.iter().filter_map(|step| match &step.change {
            Change::Install(members) => Some(members),
            _ => None,
        });
        installed.flat_map(move |members| {
            let retention = members.nonempty_iter().map(|member| member.spec.retention).max();
            members.iter().filter_map(move |member| {
                let id = member.predecessor.as_ref()?;
                let held = observed.containers.iter().find(|held| held.id.as_ref() == Some(id))?;
                let overlaps = members.len() == NonZero::<usize>::MIN && member.spec.started && Occupancy::from(&member.spec.body).can_run_beside(held);
                Some((&member.spec, held, retention, overlaps))
            })
        })
    }

    pub fn interrupted<'plan>(&'plan self, observed: &'plan Observation) -> impl Iterator<Item = &'plan ContainerSpec> {
        self.replacements(observed).filter_map(|(spec, held, _, overlaps)| (!overlaps && is_active(held)).then_some(spec))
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
            let (joined, apart): (Vec<_>, Vec<_>) = parts.into_iter().partition(|(held, reached, _)| !(held.is_disjoint(&owners) && reached.is_disjoint(&touched)));
            let whole = joined.into_iter().chain([(owners, touched, vec![step])]).reduce(|(mut held, mut known, mut kept), (others, reached, next)| {
                held.extend(others);
                known.extend(reached);
                kept.extend(next);
                (held, known, kept)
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

// --- [OBSERVED_CONTAINERS]

fn named(observed: &Observation) -> impl Iterator<Item = NamedContainer<'_>> {
    observed.listed.iter().flat_map(NamedContainer::listed).chain(observed.containers.iter().filter_map(NamedContainer::inspected))
}

fn status(held: &ContainerInspectResponse) -> Option<ContainerStateStatusEnum> { held.state.as_ref()?.status }

// --- [PLANS]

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
        match self.orphans_finished(project).await {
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
            Change::Install(members) => match members.as_ref().as_slice() {
                [Member { spec, predecessor: None, .. }] if spec.uploads.is_empty() && spec.retention == Retention::Remove && !spec.fixed_ports => {
                    let (body, storage) = self.container_body(spec).await?;
                    let id = self.create_named(spec, &spec.name, inherit_storage(spec, body, &storage, &[])?).await?;
                    self.start(spec, &id).await?;
                    Ok(vec![id])
                }
                _ => self.replace(members).await,
            },
            Change::Keep { id, spec, update, run } => {
                if let Some(body) = update {
                    self.api().update_container(&id, *body).await.map_err(DockerError::operation("update", &spec.name))?;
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
            Change::Settle { name, transactions } => {
                self.settle_each(project, |held| transactions.get(&held.id).copied()).await?;
                Ok(vec![name])
            }
            Change::Remove { resource, id } => {
                match resource {
                    Resource::Network(name) => self.remove_network(&name, &id).await?,
                    _ => self.stop_and_remove(&id).await?,
                }
                Ok(vec![id])
            }
        }
    }
}
