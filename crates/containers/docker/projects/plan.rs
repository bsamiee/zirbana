use core::num::NonZero;
use core::time::Duration;
use core::{iter, mem, slice};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, ContainerStateStatusEnum, ContainerUpdateBody, HealthStatusEnum, Network, NetworkCreateRequest, VolumeCreateRequest};
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::{NEVec, NonEmptyIterator, nev};
use petgraph::algo::tarjan_scc;
use petgraph::graphmap::DiGraphMap;
use petgraph::unionfind::UnionFind;
use zirbana_registry::PinnedImage;

use crate::client::Docker;
use crate::containers::comparison::{Comparison, Difference};
use crate::containers::{ContainerSpec, auto_removes, id_of, instant, is_active, is_completed, is_running, labels, name_of};
use crate::errors::{Conflict, ConflictOwner, DockerError, unclaimed};
use crate::networks;
use crate::projects::replacement::{Handover, Member, Named, Occupancy, Phase, Record, Transaction};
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
    Settle { name: String, transaction: String, handover: Handover },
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

    fn members(&self) -> &[Member] {
        match self {
            Self::Install(members) => members.as_ref().as_slice(),
            _ => &[],
        }
    }

    fn into_members(self) -> Vec<Member> {
        match self {
            Self::Install(members) => members.into(),
            Self::Keep { id, spec, .. } => vec![Member { spec: *spec, predecessor: Some(id), reasons: vec![Difference::Dependency] }],
            _ => Vec::new(),
        }
    }

    fn starting(&self) -> impl Iterator<Item = &ContainerSpec> {
        let kept = match self {
            Self::Keep { spec, run: Some(_), .. } => Some(spec.as_ref()),
            _ => None,
        };
        self.members().iter().map(|member| &member.spec).chain(kept)
    }

    fn entering(&self) -> impl Iterator<Item = Occupancy<'_>> {
        let is_up = matches!(self, Self::Keep { run: Some(Run::Probe), .. });
        self.starting().filter(move |spec| spec.started && !is_up).map(|spec| Occupancy::from(&spec.body))
    }

    fn inputs(&self) -> impl Iterator<Item = Resource> {
        let images = self.members().iter().map(|member| Resource::Image(member.spec.image.reference.clone()));
        let joined = self.starting().flat_map(|spec| {
            let networks = spec.networks().map(|(network, _)| Resource::Network(network.clone()));
            networks.chain(spec.volumes().map(|volume| Resource::Volume(volume.to_owned())))
        });
        images.chain(joined)
    }

    fn departing(&self) -> impl Iterator<Item = &String> {
        let removed = match self {
            Self::Remove { id, .. } => Some(id),
            _ => None,
        };
        self.members().iter().filter_map(|member| member.predecessor.as_ref()).chain(removed)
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

struct Ownership<'plan> {
    project: &'plan Project,
    home: Option<&'plan str>,
    is_whole: bool,
}

impl<'plan> Ownership<'plan> {
    fn new(project: &'plan Project, specs: &[&'plan ContainerSpec], observed: &'plan Observation) -> Self {
        let mut projects = iter::once(project).chain(specs.iter().map(|spec| &spec.project));
        let home = observed.home.as_deref().or_else(|| projects.find_map(|owned| Some(owned.owner.as_ref()?.home.as_str())));
        Self { project, home, is_whole: specs.is_empty() && home.is_none() }
    }

    fn covers(&self, labels: Option<&HashMap<String, String>>) -> bool {
        let home = self.project.namespace.value(labels, Label::Home);
        self.project.owns(labels) && (self.is_whole || home.is_none() || home == self.home)
    }
}

struct Settlement<'index> {
    transaction: &'index Transaction,
    handover: Handover,
}

impl Settlement<'_> {
    fn resource(&self) -> Resource { Resource::Replacement(self.transaction.name().to_owned()) }

    fn step(&self) -> Step { Step { change: Change::Settle { name: self.transaction.name().to_owned(), transaction: self.transaction.id.clone(), handover: self.handover }, .. } }
}

struct Standing<'plan> {
    held: Option<&'plan ContainerInspectResponse>,
    is_renamed: bool,
    is_restored: bool,
    needs: BTreeSet<Resource>,
}

struct Index<'plan> {
    observed: &'plan Observation,
    specs: Vec<&'plan ContainerSpec>,
    ownership: Ownership<'plan>,
    requests: BTreeMap<String, NetworkCreateRequest>,
    networks: BTreeMap<&'plan str, &'plan Network>,
    ours: BTreeMap<&'plan str, &'plan ContainerInspectResponse>,
    transactions: Vec<Transaction>,
}

impl<'plan> Index<'plan> {
    fn new(project: &'plan Project, specs: Vec<&'plan ContainerSpec>, observed: &'plan Observation) -> Self {
        let ownership = Ownership::new(project, &specs, observed);
        let networks = observed.networks.iter().filter(|held| ownership.covers(held.labels.as_ref())).filter_map(|held| Some((held.name.as_deref()?, held))).collect();
        let requests = networks::requested(project, specs.iter().copied());
        let ours = observed.containers.iter().filter(|held| ownership.covers(labels(held))).filter_map(|held| Some((name_of(held)?, held))).collect::<BTreeMap<_, _>>();
        let mut transactions = Transaction::read(project, ours.values().copied().filter_map(Named::inspected));
        transactions.retain(|transaction| specs.iter().any(|spec| transaction.concerns(&spec.name)));
        Self { observed, specs, ownership, requests, networks, ours, transactions }
    }

    fn volumes(&self) -> impl Iterator<Item = (&'plan str, &'plan ContainerSpec)> { self.specs.iter().flat_map(|spec| spec.volumes().map(move |volume| (volume, *spec))) }

    fn members(&self, network: &Network) -> Option<&'plan BTreeSet<String>> { self.observed.network_members.get(network.id.as_ref()?) }

    // --- [CONFLICTS]

    fn conflicts(&self) -> Result<Vec<Conflict>, DockerError> {
        let differing = self.differing_networks()?;
        Ok(self.taken_names().chain(differing).chain(self.foreign_endpoints()).chain(self.foreign_networks()).chain(self.taken_volumes()).collect())
    }

    fn named(&self) -> impl Iterator<Item = Named<'plan>> { self.observed.listed.iter().flat_map(Named::listed).chain(self.observed.containers.iter().filter_map(Named::inspected)) }

    fn taken_names(&self) -> impl Iterator<Item = Conflict> {
        let holds = |spec: &ContainerSpec, held: &Named<'_>| {
            let managers = [spec.body.labels.as_ref(), held.labels].map(|labels| self.ownership.project.namespace.value(labels, Label::Manager));
            spec.project.shares(held.labels) && managers.iter().all_equal()
        };
        let taken = self.named().filter(|held| self.specs.iter().any(|spec| spec.name == held.name && !holds(spec, held)));
        let taken = taken.unique_by(|held| held.name).sorted_by_key(|held| held.name);
        taken.map(|held| Conflict { name: held.name.to_owned(), owner: ConflictOwner::Container(held.id.map(str::to_owned)) })
    }

    fn differing_networks(&self) -> Result<Vec<Conflict>, DockerError> {
        let requested = self.observed.networks.iter().filter_map(|held| Some((self.requests.get(held.name.as_ref()?)?, held)));
        let compared = requested.map(|(request, held)| {
            let owner = networks::conflict(&self.ownership.project.namespace, request, held)?;
            Ok(owner.map(|owner| Conflict { name: request.name.clone(), owner }))
        });
        compared.filter_map(Result::transpose).collect()
    }

    fn foreign_endpoints(&self) -> impl Iterator<Item = Conflict> {
        let own = self.named().filter(|held| self.ownership.covers(held.labels)).filter_map(|held| held.id);
        let known = own.chain(self.observed.helpers.iter().map(String::as_str)).collect::<BTreeSet<_>>();
        let joined = self.requests.keys().filter_map(move |name| Some((name, self.members(self.networks.get(name.as_str())?)?)));
        let endpoints = joined.flat_map(|(name, members)| members.iter().map(move |id| (name, id)));
        let foreign = endpoints.filter(move |(_, id)| !known.contains(id.as_str()));
        foreign.map(|(name, id)| Conflict { name: name.clone(), owner: ConflictOwner::ForeignEndpoint(id.clone()) })
    }

    fn foreign_networks(&self) -> impl Iterator<Item = Conflict> {
        let foreign = self.observed.networks.iter().filter(|held| !self.ownership.covers(held.labels.as_ref())).filter_map(|held| held.name.as_deref()).collect::<BTreeSet<_>>();
        let standing = self.specs.iter().filter_map(move |spec| self.ours.get_key_value(spec.name.as_str()));
        let joined = standing.flat_map(|(name, held)| {
            let mode = held.host_config.as_ref().and_then(|host| host.network_mode.as_ref());
            attached(held).filter(move |network| Some(*network) != mode).map(move |network| (network, *name))
        });
        let joined = joined.filter(move |(network, _)| !self.requests.contains_key(*network) && foreign.contains(network.as_str()));
        joined.map(|(network, container)| Conflict { name: network.clone(), owner: ConflictOwner::ForeignNetwork { container: container.to_owned() } })
    }

    fn taken_volumes(&self) -> impl Iterator<Item = Conflict> {
        let taken = self.volumes().filter(move |(volume, spec)| self.observed.volumes.iter().any(|held| held.name == *volume && !spec.owns_volume(&held.labels)));
        taken.map(|(volume, _)| volume).unique().map(|volume| Conflict { name: volume.to_owned(), owner: ConflictOwner::Volume })
    }

    // --- [REPLACEMENTS]

    fn settlements(&self) -> Result<Vec<Settlement<'_>>, DockerError> {
        let decided = self.transactions.iter().map(|transaction| Ok(self.handover(transaction)?.map(|handover| Settlement { transaction, handover })));
        decided.filter_map(Result::transpose).collect()
    }

    fn handover(&self, transaction: &Transaction) -> Result<Option<Handover>, DockerError> {
        let candidates = transaction.candidates().map(|record| self.ours.get(record.address.as_str()).copied()).collect::<Option<Vec<_>>>().unwrap_or_default();
        let all_are = |test: fn(&ContainerInspectResponse) -> bool| !candidates.is_empty() && candidates.iter().all(|held| test(held));
        match transaction.phase() {
            Phase::Preparing | Phase::Leaving(_) => Ok(Some(Handover::Resume)),
            Phase::Installed if all_are(|held| is_active(held) || status(held) == Some(ContainerStateStatusEnum::CREATED)) => Ok(Some(Handover::Resume)),
            Phase::Installed => Ok(Some(Handover::RollBack)),
            Phase::Kept => {
                let members = self.specs.iter().filter(|spec| transaction.concerns(&spec.name)).collect::<Vec<_>>();
                let changes = members.iter().map(|spec| self.compare(spec, &self.standing(spec, &[]))).collect::<Result<Vec<_>, _>>()?;
                let is_changed = changes.iter().any(|change| matches!(change, Change::Install(_)));
                let retention = members.iter().map(|spec| spec.retention).max().unwrap_or_default();
                let serves = all_are(|held| is_running(held) || is_completed(held));
                is_changed.then(|| transaction.superseded(&self.observed.serving, retention, serves)).transpose()
            }
        }
    }

    fn standing(&self, spec: &ContainerSpec, settlements: &[Settlement<'_>]) -> Standing<'plan> {
        let settling = settlements.iter().filter(|settlement| settlement.transaction.concerns(&spec.name)).collect::<Vec<_>>();
        let holder = settling.iter().find_map(|settlement| settlement.transaction.holder(&spec.name, settlement.handover));
        let is_recorded = settling.iter().flat_map(|settlement| &settlement.transaction.records).any(|record| record.address == spec.name);
        let untouched = (!is_recorded).then_some(&spec.name);
        let held = holder.map(|record| &record.address).or(untouched).and_then(|address| self.ours.get(address.as_str()).copied());
        let is_former = |other: &ContainerInspectResponse| spec.replaces.as_deref().is_some_and(|former| [name_of(other), other.id.as_deref()].contains(&Some(former)));
        Standing {
            held: held.or_else(|| self.ours.values().copied().find(|other| is_former(other))),
            is_renamed: held.is_none(),
            is_restored: holder.is_some_and(Record::was_running),
            needs: settling.iter().map(|settlement| settlement.resource()).collect(),
        }
    }

    // --- [CONTAINERS]

    fn compare(&self, spec: &ContainerSpec, standing: &Standing<'_>) -> Result<Change, DockerError> {
        let Some(held) = standing.held else { return Ok(Change::Install(nev![Member { spec: spec.clone(), .. }])) };
        let id = id_of(held)?.to_owned();
        let Comparison { differences, update } = spec.compare(held)?;
        let additional = [
            standing.is_renamed.then_some(Difference::NAME),
            (!networks::connected(spec, held, |name| self.networks.get(name)?.id.as_deref())).then_some(Difference::NETWORKS),
            self.observed.pending_restart.contains(&id).then_some(Difference::PendingRestart),
        ];
        let reasons = differences.into_iter().chain(additional.into_iter().flatten()).collect::<Vec<_>>();
        Ok(if reasons.is_empty() {
            let run = if standing.is_restored { None } else { self.run(spec, held)? };
            Change::Keep { id, spec: Box::new(spec.clone()), update: update.map(Box::new), run }
        } else {
            Change::Install(nev![Member { spec: spec.clone(), predecessor: Some(id), reasons }])
        })
    }

    fn run(&self, spec: &ContainerSpec, held: &ContainerInspectResponse) -> Result<Option<Run>, DockerError> {
        let stated = spec.request().healthcheck;
        let recorded = held.config.as_ref().and_then(|config| config.healthcheck.as_ref());
        let test = [stated.as_ref(), recorded].into_iter().flatten().find_map(|health| health.test.as_deref());
        let is_repeated = test.and_then(<[String]>::first).is_some_and(|word| word != "NONE");
        let is_healthy = held.state.as_ref().and_then(|state| state.health.as_ref()?.status) == Some(HealthStatusEnum::HEALTHY);
        let is_unproven = if is_repeated { !is_healthy } else { spec.probe.check.is_some() && !self.is_known_ready(spec, held)? };
        Ok(match status(held) {
            _ if !spec.started => None,
            Some(ContainerStateStatusEnum::CREATED | ContainerStateStatusEnum::STOPPED | ContainerStateStatusEnum::EXITED) => Some(Run::Start),
            Some(ContainerStateStatusEnum::RESTARTING | ContainerStateStatusEnum::PAUSED) => Some(Run::Probe),
            Some(ContainerStateStatusEnum::RUNNING) => is_unproven.then_some(Run::Probe),
            _ => None,
        })
    }

    fn is_known_ready(&self, spec: &ContainerSpec, held: &ContainerInspectResponse) -> Result<bool, DockerError> {
        let started = instant("start of a container", held.state.as_ref().and_then(|state| state.started_at.as_deref()))?;
        let is_past_starting = |at: Timestamp| Duration::try_from(self.observed.time.duration_since(at)).is_ok_and(|running| running > spec.probe.within);
        let has_restarted = held.restart_count.is_some_and(|count| count > 0);
        Ok(held.id.as_ref().is_some_and(|id| self.observed.ready.contains(id)) && (!has_restarted || started.is_some_and(is_past_starting)))
    }

    fn steps(&self, set: &[ContainerSpec], settlements: &[Settlement<'_>]) -> Result<Vec<Step>, DockerError> {
        let compared = set.iter().map(|spec| {
            let standing = self.standing(spec, settlements);
            Ok(Step { change: self.compare(spec, &standing)?, needs: standing.needs })
        });
        let mut steps = compared.collect::<Result<Vec<_>, DockerError>>()?;
        let is_durable = set.iter().all(|spec| spec.project.owner.is_none() && !auto_removes(spec.body.host_config.as_ref()));
        let first = steps.iter().position(|step| is_durable && matches!(step.change, Change::Install(_)));
        let joined = first.and_then(|first| Step::joined(steps.drain(first..)));
        let in_turn = steps.into_iter().chain(joined).scan(BTreeSet::new(), |previous, step| {
            let is_starting = step.change.starting().next().is_some();
            let earlier = is_starting.then(|| mem::replace(previous, step.change.resources().into_iter().collect()));
            Some(Step { needs: step.needs.into_iter().chain(earlier.into_iter().flatten()).collect(), ..step })
        });
        Ok(in_turn.collect())
    }

    fn orphans(&self, planned: &[Step]) -> Result<Vec<Step>, DockerError> {
        let names = self.specs.iter().map(|spec| spec.name.as_str());
        let settled = names.chain(self.transactions.iter().flat_map(|transaction| &transaction.records).map(|record| record.address.as_str())).collect::<BTreeSet<_>>();
        let taken = planned.iter().flat_map(|step| step.change.departing()).collect::<BTreeSet<_>>();
        let is_separate = |held: &ContainerInspectResponse| {
            let is_labelled = |label: Label| self.ownership.project.namespace.value(labels(held), label).is_some();
            held.id.as_ref().is_some_and(|id| self.observed.serving.contains(id)) || is_labelled(Label::Session) || is_labelled(Label::Manager)
        };
        let left = self.ours.iter().filter(|(name, held)| !(self.observed.retain_others || settled.contains(*name) || is_separate(held)));
        let left = left.map(|(name, held)| Ok::<_, DockerError>((*name, id_of(held)?.to_owned()))).filter_ok(|(_, id)| !taken.contains(id));
        left.map_ok(|(name, id)| Step { change: Change::Remove { resource: Resource::Container(name.to_owned()), id }, .. }).collect()
    }

    // --- [RELEASES]

    fn occupants(&self, change: &Change, releases: &BTreeMap<String, Resource>) -> BTreeSet<Resource> {
        let own = change.resources().into_iter().collect::<BTreeSet<_>>();
        let entering = change.entering().collect::<Vec<_>>();
        let leaving = self.ours.values().filter(|held| held.state.is_none() || is_active(held)).filter_map(|held| Some((held, releases.get(held.id.as_ref()?)?)));
        leaving.filter(|(held, by)| !own.contains(by) && entering.iter().any(|next| next.conflicts(held))).map(|(_, by)| by.clone()).collect()
    }

    fn unused_networks(&self, releases: &BTreeMap<String, Resource>) -> impl Iterator<Item = Step> {
        let unused = self.networks.iter().filter(move |(name, _)| !(self.observed.retain_others || self.requests.contains_key(**name)));
        unused.filter_map(move |(name, network)| {
            let joined = self.observed.containers.iter().filter(|held| attached(held).any(|joined| joined == name)).filter_map(|held| held.id.as_ref());
            let needs = self.members(network)?.iter().chain(joined).map(|id| releases.get(id).cloned()).collect::<Option<_>>()?;
            Some(Step { change: Change::Remove { resource: Resource::Network((*name).to_owned()), id: network.id.clone()? }, needs })
        })
    }

    // --- [PROVISIONS]

    fn provisions(&self, steps: &[Step]) -> BTreeMap<Resource, Change> {
        let images = steps.iter().flat_map(|step| step.change.members()).map(|member| Change::Pull(member.spec.image.clone()));
        let networks = self.requests.values().filter(|request| !self.networks.contains_key(request.name.as_str())).map(|request| Change::CreateNetwork(Box::new(request.clone())));
        let missing = self.volumes().filter(|(volume, _)| !self.observed.volumes.iter().any(|held| held.name == *volume)).unique_by(|(volume, _)| *volume);
        let volumes = missing.map(|(volume, spec)| {
            let project = self.ownership.project;
            let labels = project.labels().into_iter().chain(project.namespace.keyed([(Label::Name, &spec.identity)])).collect();
            Change::CreateVolume(Box::new(VolumeCreateRequest { name: Some(volume.to_owned()), labels: Some(labels), ..VolumeCreateRequest::default() }))
        });
        images.chain(networks).chain(volumes).map(|change| (change.resources().first().clone(), change)).collect()
    }

    fn provisioned(&self, steps: Vec<Step>) -> Vec<Step> {
        let provisions = self.provisions(&steps);
        let inputs = steps.iter().map(|step| step.change.inputs().filter(|input| provisions.contains_key(input)).collect::<BTreeSet<_>>()).collect::<Vec<_>>();
        let needs = iter::zip(&steps, &inputs).map(|(step, own)| {
            let successors = iter::zip(&steps, &inputs).filter(|(next, _)| step.change.is_removal() && step.provides(&next.needs));
            step.needs.iter().chain(own).chain(successors.flat_map(|(_, next)| next)).cloned().collect::<BTreeSet<_>>()
        });
        let needs = needs.collect::<Vec<_>>();
        let changes = iter::zip(steps, needs).map(|(step, needs)| Step { needs, ..step });
        provisions.into_values().map(|change| Step { change, .. }).chain(changes).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVED_CONTAINERS]

fn attached(held: &ContainerInspectResponse) -> impl Iterator<Item = &String> { held.network_settings.iter().flat_map(|settings| settings.networks.iter().flat_map(HashMap::keys)) }

fn status(held: &ContainerInspectResponse) -> Option<ContainerStateStatusEnum> { held.state.as_ref()?.status }

// --- [PLANS]

fn releases(steps: &[Step], settlements: &[Settlement<'_>]) -> BTreeMap<String, Resource> {
    let settled = settlements.iter().flat_map(|settlement| settlement.transaction.released(settlement.handover).map(move |id| (id.to_owned(), settlement.resource())));
    let changed = steps.iter().flat_map(|step| step.change.departing().map(move |id| (id.clone(), step.change.resources().first().clone())));
    settled.chain(changed).collect()
}

fn needs_of<'step>(steps: impl IntoIterator<Item = &'step Step>) -> BTreeSet<Resource> { steps.into_iter().flat_map(|step| step.needs.iter().cloned()).collect() }

fn ordered(steps: Vec<Step>) -> Vec<Step> {
    let producers = steps.iter().enumerate().flat_map(|(position, step)| step.change.resources().into_iter().map(move |resource| (resource, position))).collect::<BTreeMap<_, _>>();
    let waits = steps.iter().enumerate().flat_map(|(position, step)| {
        let needed = step.needs.iter().filter_map(|need| producers.get(need).copied());
        iter::once(position).chain(needed).map(move |needed| (position, needed))
    });
    let graph = DiGraphMap::<usize, ()>::from_edges(waits);
    let mut steps = steps.into_iter().enumerate().collect::<BTreeMap<_, _>>();
    let components = tarjan_scc(&graph).into_iter().map(|positions| positions.into_iter().sorted().filter_map(|position| steps.remove(&position)).collect::<Vec<_>>());
    let joined = components.filter_map(|component| match <[Step; 1]>::try_from(component) {
        Ok([step]) => Some(step),
        Err(waiting) => Step::joined(waiting),
    });
    joined.collect()
}

impl Plan {
    pub fn new(project: &Project, containers: &[ContainerSpec], sets: &[NEVec<ContainerSpec>], observed: &Observation) -> Result<Self, DockerError> {
        let index = Index::new(project, containers.iter().chain(sets.iter().flatten()).collect(), observed);
        unclaimed(index.conflicts()?)?;
        let settlements = index.settlements()?;
        let sets = containers.iter().map(slice::from_ref).chain(sets.iter().map(|set| set.as_ref().as_slice()));
        let planned = sets.map(|set| index.steps(set, &settlements)).flatten_ok().collect::<Result<Vec<_>, _>>()?;
        let settling = settlements.iter().unique_by(|settlement| settlement.transaction.name()).map(Settlement::step);
        let changes = index.orphans(&planned)?.into_iter().chain(settling).chain(planned).collect::<Vec<_>>();
        let releases = releases(&changes, &settlements);
        let waiting = changes.into_iter().map(|step| Step { needs: &step.needs | &index.occupants(&step.change, &releases), ..step });
        let steps = ordered(waiting.collect()).into_iter().chain(index.unused_networks(&releases)).collect();
        Ok(Self { steps: index.provisioned(steps) })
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
        unclaimed(refused.collect())?;
        let needed = needs_of(&steps);
        Ok(Self { steps: provisions.into_iter().filter(|step| step.provides(&needed)).chain(steps).collect() })
    }

    fn split_removals(self) -> (Vec<Step>, Vec<Step>) {
        let needed = needs_of(self.steps.iter().filter(|step| !step.change.is_removal()));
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
        let needed = needs_of(&self.steps);
        let (shared, steps): (Vec<_>, Vec<_>) = self.steps.into_iter().partition(|step| step.change.is_provision() && step.provides(&needed));
        let provided = shared.iter().flat_map(|step| step.change.resources()).collect::<BTreeSet<_>>();
        let mut connected = UnionFind::<usize>::new(steps.len());
        let touches = steps.iter().enumerate().flat_map(|(position, step)| {
            let resources = step.change.resources();
            let owners = resources.iter().filter_map(&owner).map(Either::Left).collect::<Vec<_>>();
            let touched = resources.into_iter().chain(step.needs.iter().filter(|need| !provided.contains(*need)).cloned());
            owners.into_iter().chain(touched.map(Either::Right)).map(move |touch| (touch, position))
        });
        let mut first = BTreeMap::new();
        touches.for_each(|(touch, position)| _ = connected.union(*first.entry(touch).or_insert(position), position));
        let grouped = iter::zip(connected.into_labeling(), steps).into_group_map().into_iter().sorted_by_key(|(part, _)| *part);
        let separate = grouped.map(|(_, part)| {
            let owners = part.iter().flat_map(|step| step.change.resources()).filter_map(|resource| owner(&resource)).collect();
            let inputs = needs_of(&part);
            let provisions = shared.iter().filter(|provision| provision.provides(&inputs)).cloned();
            (owners, Self { steps: provisions.chain(part).collect() })
        });
        separate.collect()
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
        plan.execute(bound, async |change| Box::pin(self.apply(project, change)).await).await
    }

    async fn apply(&self, project: &Project, change: Change) -> Result<Vec<String>, NEVec<DockerError>> {
        match change {
            Change::Pull(image) => Ok(vec![self.acquire(&image, None).await?.id.to_string()]),
            Change::CreateNetwork(request) => Ok(vec![self.ensure_network(&project.namespace, *request).await?]),
            Change::CreateVolume(request) => Ok(vec![self.ensure_volume(&project.namespace, *request).await?.name]),
            Change::Install(members) => match members.as_ref().as_slice() {
                [Member { spec, predecessor: None, .. }] if spec.uploads.is_empty() => {
                    let id = self.create(spec).await?;
                    match self.start(spec, &id).await {
                        Err(failure) => Ok(DockerError::cleaned(Err(failure), self.unfenced().stop_and_remove(&id).await)?),
                        Ok(()) => Ok(vec![id]),
                    }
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
            Change::Settle { name, transaction, handover } => {
                self.settle_each(project, |held| held.id == transaction, handover).await?;
                Ok(vec![name])
            }
            Change::Remove { resource, id } => {
                match resource {
                    Resource::Network(_) => self.remove_network(&id).await?,
                    _ => self.stop_and_remove(&id).await?,
                }
                Ok(vec![id])
            }
        }
    }
}
