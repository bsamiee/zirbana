use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, ContainerStateStatusEnum, ContainerUpdateBody, HealthStatusEnum, HostConfig, Network, NetworkCreateRequest, VolumeCreateRequest};
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use itertools::Itertools;
use nonempty_collections::{NEVec, NonEmptyIterator, nev};
use petgraph::algo::tarjan_scc;
use petgraph::graphmap::DiGraphMap;
use zirbana_registry::PinnedImage;

use crate::client::Docker;
use crate::containers::comparison::{Difference, live_update};
use crate::containers::{ContainerSpec, auto_removes, id_of, is_active, is_completed, is_running, labels, name_of};
use crate::errors::{Conflict, ConflictOwner, DockerError, unclaimed};
use crate::networks;
use crate::projects::replacement::{Handover, Member, Occupancy, Record, Retention, Transaction};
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

#[derive(Debug, PartialEq)]
pub enum Change {
    Pull(PinnedImage),
    CreateNetwork(Box<NetworkCreateRequest>),
    CreateVolume(Box<VolumeCreateRequest>),
    Install(NEVec<Member>),
    Keep { id: String, spec: Box<ContainerSpec>, update: Option<Box<ContainerUpdateBody>>, run: Option<Run> },
    Settle { name: String, handover: Handover },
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

    fn starting(&self) -> Vec<&ContainerSpec> {
        match self {
            Self::Install(members) => members.iter().map(|member| &member.spec).collect(),
            Self::Keep { spec, run: Some(_), .. } => vec![spec],
            _ => Vec::new(),
        }
    }

    fn into_members(self) -> Vec<Member> {
        match self {
            Self::Install(members) => members.into(),
            Self::Keep { id, spec, .. } => vec![Member { spec: *spec, predecessor: Some(id), reasons: vec![Difference::Dependency] }],
            _ => Vec::new(),
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct Step {
    pub change: Change,
    pub needs: BTreeSet<Resource> = BTreeSet::new(),
}

impl Step {
    fn joined(steps: impl IntoIterator<Item = Self>) -> Option<Self> {
        let (members, needs): (Vec<_>, Vec<_>) = steps.into_iter().map(|step| (step.change.into_members(), step.needs)).unzip();
        let change = Change::Install(NEVec::try_from_vec(members.into_iter().flatten().collect())?);
        let images = change.starting().into_iter().map(|spec| Resource::Image(spec.image.reference.clone())).collect::<BTreeSet<_>>();
        let own = change.resources().into_iter().collect::<BTreeSet<_>>();
        let needs = needs.into_iter().flatten().chain(images).filter(|need| !own.contains(need)).collect();
        Some(Self { change, needs })
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub steps: Vec<Step>,
}

impl Plan {
    pub fn new(project: &Project, containers: &[ContainerSpec], sets: &[NEVec<ContainerSpec>], observed: &Observation) -> Result<Self, DockerError> {
        let index = Index::new(project, containers.iter().chain(sets.iter().flatten()).collect(), observed);
        unclaimed(index.conflicts()?)?;
        let standing = index.specs.iter().map(|spec| Ok((spec.name.as_str(), index.standing(spec)?))).collect::<Result<BTreeMap<_, _>, DockerError>>()?;
        let handovers = standing.values().filter_map(|standing| standing.settles.clone()).collect::<BTreeMap<_, _>>();
        let mut steps = index.orphans(&standing)?;
        for set in containers.iter().map(core::slice::from_ref).chain(sets.iter().map(|set| set.as_ref().as_slice())) {
            steps.extend(index.steps(set, &standing)?);
        }
        let released = index.released(&steps, &handovers);
        let waits = steps.iter().map(|step| (index.occupants(&step.change, &released), index.products(&step.change))).collect::<Vec<_>>();
        for (occupants, products) in &waits {
            let leaving = steps.iter_mut().filter(|step| matches!(&step.change, Change::Remove { resource, .. } if occupants.contains(resource)));
            leaving.for_each(|step| step.needs.extend(products.iter().cloned()));
        }
        steps.iter_mut().zip(waits).for_each(|(step, (occupants, _))| step.needs.extend(occupants));
        steps.extend(index.unused_networks(&steps, &released)?);
        steps.extend(handovers.into_iter().map(|(name, handover)| Step { change: Change::Settle { name, handover }, .. }));
        steps.extend(index.missing.into_values().map(|change| Step { change, .. }));
        let steps = ordered(steps);
        let installed = steps.iter().filter(|step| matches!(step.change, Change::Install(_))).flat_map(|step| step.change.starting()).map(|spec| spec.image.clone());
        let mut planned = installed.unique_by(|image| image.reference.clone()).map(|image| Step { change: Change::Pull(image), .. }).collect::<Vec<_>>();
        planned.extend(steps);
        Ok(Self { steps: planned })
    }

    pub async fn execute<E>(self, bound: NonZero<usize>, apply: impl AsyncFn(Change) -> Result<Vec<(Resource, String)>, NEVec<E>>) -> Progress<E> {
        let (mut waiting, mut running, mut completed, mut failed) = (self.steps, FuturesUnordered::new(), BTreeMap::new(), Vec::new());
        loop {
            let free = bound.get().saturating_sub(running.len());
            let ready = waiting.extract_if(.., |step| step.needs.iter().all(|need| completed.contains_key(need))).take(free);
            running.extend(ready.map(async |step| {
                let resource = step.change.resources().first().clone();
                apply(step.change).await.map_err(|faults| faults.into_iter().map(|fault| (resource.clone(), fault)).collect::<Vec<_>>())
            }));
            match running.next().await {
                Some(Ok(outputs)) => completed.extend(outputs),
                Some(Err(faults)) => failed.extend(faults),
                None => {
                    let withheld = waiting.iter().flat_map(|step| step.change.resources()).collect::<Vec<_>>();
                    withheld.iter().for_each(|resource| tracing::warn!(%resource, "left as it was, as a change it needs failed"));
                    break Progress { completed, failed, withheld };
                }
            }
        }
    }
}

#[derive(Debug)]
pub struct Progress<E> {
    pub completed: BTreeMap<Resource, String>,
    pub failed: Vec<(Resource, E)>,
    pub withheld: Vec<Resource>,
}

struct Standing<'plan> {
    held: Option<&'plan ContainerInspectResponse>,
    restores: bool = false,
    renamed: bool = false,
    settles: Option<(String, Handover)> = None,
}

struct Index<'plan> {
    project: &'plan Project,
    observed: &'plan Observation,
    specs: Vec<&'plan ContainerSpec>,
    requests: BTreeMap<String, NetworkCreateRequest>,
    missing: BTreeMap<Resource, Change>,
    networks: BTreeMap<&'plan str, &'plan Network>,
    ours: BTreeMap<&'plan str, &'plan ContainerInspectResponse>,
    transactions: Vec<Transaction>,
}

impl<'plan> Index<'plan> {
    fn new(project: &'plan Project, specs: Vec<&'plan ContainerSpec>, observed: &'plan Observation) -> Self {
        let requests = networks::requested(project, specs.iter().copied());
        let mut index = Self { project, observed, specs, requests, missing: BTreeMap::new(), networks: BTreeMap::new(), ours: BTreeMap::new(), transactions: Vec::new() };
        index.networks = observed.networks.iter().filter(|held| !index.is_foreign_network(held.labels.as_ref())).filter_map(|held| Some((held.name.as_deref()?, held))).collect();
        index.ours = observed.containers.iter().filter(|held| !index.is_foreign(labels(held))).filter_map(|held| Some((name_of(held)?, held))).collect();
        index.transactions = Transaction::read(project, index.ours.iter().map(|(&address, held)| (address, held.id.as_deref(), labels(held))));
        let networks = index.requests.values().filter(|request| !index.networks.contains_key(request.name.as_str())).map(|request| Change::CreateNetwork(Box::new(request.clone())));
        let volumes = index.volumes().filter(|(volume, _)| !observed.volumes.iter().any(|held| held.name == *volume)).unique_by(|(volume, _)| *volume).map(|(volume, spec)| {
            let labels = project.labels().into_iter().chain(project.namespace.keyed([(Label::Name, &spec.identity)])).collect();
            Change::CreateVolume(Box::new(VolumeCreateRequest { name: Some(volume.to_owned()), labels: Some(labels), ..VolumeCreateRequest::default() }))
        });
        index.missing = volumes.chain(networks).map(|change| (change.resources().first().clone(), change)).collect();
        index
    }

    fn is_outside(&self, labels: Option<&HashMap<String, String>>, home: Option<&str>) -> bool {
        let scoped = !self.specs.is_empty() || self.observed.home.is_some();
        !self.project.owns(labels) || scoped && self.project.namespace.value(labels, Label::Home).is_some_and(|held| Some(held) != home)
    }

    fn home(&self) -> Option<&str> { self.specs.iter().find_map(|spec| Some(spec.project.owner.as_ref()?.home.as_str())) }

    fn is_foreign(&self, labels: Option<&HashMap<String, String>>) -> bool { self.is_outside(labels, self.home()) }

    fn is_foreign_network(&self, labels: Option<&HashMap<String, String>>) -> bool { self.is_outside(labels, self.observed.home.as_deref().or(self.home())) }

    fn volumes(&self) -> impl Iterator<Item = (&'plan str, &'plan ContainerSpec)> { self.specs.iter().flat_map(|spec| spec.volumes().map(move |volume| (volume, *spec))) }

    fn members(&self, network: &Network) -> Option<&'plan BTreeSet<String>> { self.observed.network_members.get(network.id.as_ref()?) }

    fn transaction(&self, name: &str) -> Option<&Transaction> { self.transactions.iter().find(|transaction| transaction.concerns(name)) }

    // --- [CONFLICTS]

    fn conflicts(&self) -> Result<Vec<Conflict>, DockerError> {
        let manager = |labels| self.project.namespace.value(labels, Label::Manager);
        let listed = self.observed.listed.iter().flat_map(|held| held.names.iter().flatten().map(move |name| (name.trim_start_matches('/'), held.id.as_ref(), held.labels.as_ref())));
        let named = listed.chain(self.observed.containers.iter().filter_map(|held| Some((name_of(held)?, held.id.as_ref(), labels(held)))));
        let taken = named.filter(|&(name, _, labels)| self.specs.iter().any(|spec| spec.name == name && (self.is_foreign(labels) || manager(labels) != manager(spec.body.labels.as_ref()))));
        let taken = taken.unique_by(|(name, ..)| *name).sorted_by_key(|(name, ..)| *name).map(|(name, id, _)| (name.to_owned(), ConflictOwner::Container(id.cloned())));
        let requested = self.observed.networks.iter().filter_map(|held| self.requests.get(held.name.as_ref()?).map(|request| (request, held)));
        let differing = requested
            .map(|(request, held)| Ok(networks::conflict(&self.project.namespace, request, (held.id.as_ref(), held.labels.as_ref()), held)?.map(|owner| (request.name.clone(), owner))))
            .filter_map(Result::transpose)
            .collect::<Result<Vec<_>, DockerError>>()?;
        let endpoints = self.requests.keys().filter_map(|name| Some((name, *self.networks.get(name.as_str())?)));
        let endpoints = endpoints.flat_map(|(name, network)| {
            let foreign = self
                .members(network)
                .into_iter()
                .flatten()
                .filter(|id| !self.observed.helpers.contains(*id))
                .filter(|id| !self.observed.containers.iter().any(|held| held.id.as_ref() == Some(id) && !self.is_foreign_network(labels(held))));
            foreign.map(|id| (name.clone(), ConflictOwner::ForeignEndpoint(id.clone())))
        });
        let foreign = |name: &String| self.observed.networks.iter().any(|held| held.name.as_ref() == Some(name) && self.is_foreign_network(held.labels.as_ref()));
        let is_mode = |held: &ContainerInspectResponse, network: &str| held.host_config.as_ref().and_then(|host| host.network_mode.as_deref()).is_some_and(|mode| mode == network);
        let joined = |held: &'plan ContainerInspectResponse| attached(held).filter(move |network| !is_mode(held, network)).map(move |network| (network, name_of(held).unwrap_or_default()));
        let attached = self.specs.iter().filter_map(|spec| self.ours.get(spec.name.as_str()).copied()).flat_map(joined);
        let attached = attached.filter(|(network, _)| !self.requests.contains_key(*network) && foreign(network));
        let attached = attached.map(|(network, container)| (network.clone(), ConflictOwner::ForeignNetwork { container: container.to_owned() }));
        let volumes = self.volumes().filter(|(volume, spec)| self.observed.volumes.iter().any(|held| held.name == *volume && !spec.owns_volume(&held.labels)));
        let volumes = volumes.map(|(volume, _)| volume).unique().map(|volume| (volume.to_owned(), ConflictOwner::Volume));
        Ok(taken.chain(differing).chain(endpoints).chain(attached).chain(volumes).map(|(name, owner)| Conflict { name, owner }).collect())
    }

    // --- [CONTAINERS]

    fn can_serve(&self, record: &Record) -> bool {
        let is_unstarted = |held: &ContainerInspectResponse| held.state.as_ref().and_then(|state| state.status) == Some(ContainerStateStatusEnum::CREATED);
        self.ours.get(record.address.as_str()).is_some_and(|held| is_active(held) || is_unstarted(held))
    }

    fn standing(&self, spec: &ContainerSpec) -> Result<Standing<'plan>, DockerError> {
        let named = self.ours.get(spec.name.as_str()).copied();
        let former = || spec.replaces.as_ref().and_then(|former| self.ours.iter().find(|(name, held)| *name == former || held.id.as_ref() == Some(former))).map(|(_, held)| *held);
        let standing = |held: Option<_>| held.map_or_else(|| Standing { held: former(), renamed: true, .. }, |held| Standing { held: Some(held), .. });
        let Some(transaction) = self.transaction(&spec.name) else { return Ok(standing(named)) };
        let handover = match transaction.is_kept() {
            true if !matches!(self.compare(spec, &standing(named))?, Change::Install(_)) => return Ok(standing(named)),
            true if transaction.has_lost_predecessors() =>
                if spec.retention == Retention::Remove {
                    Handover::Complete
                } else {
                    Handover::Archive
                },
            true => transaction.superseded(&self.observed.serving, spec.retention, named.is_some_and(|held| is_running(held) || is_completed(held)))?,
            false if transaction.is_installed() && !transaction.has_lost_predecessors() && !transaction.candidates().all(|record| self.can_serve(record)) => Handover::RollBack,
            false => Handover::Resume,
        };
        let holder = transaction.holder(&spec.name, handover);
        let untouched = named.filter(|_| !transaction.records.iter().any(|record| record.address == spec.name));
        let held = holder.map_or(untouched, |record| self.ours.get(record.address.as_str()).copied());
        Ok(Standing { restores: holder.is_some_and(Record::was_running), settles: Some((transaction.name().to_owned(), handover)), ..standing(held) })
    }

    fn compare(&self, spec: &ContainerSpec, Standing { held, restores, renamed, .. }: &Standing<'_>) -> Result<Change, DockerError> {
        let Some(held) = held else { return Ok(Change::Install(nev![Member { spec: spec.clone(), .. }])) };
        let unset = HostConfig::default();
        let update = live_update(spec.body.host_config.as_ref().unwrap_or(&unset), held.host_config.as_ref().unwrap_or(&unset))?;
        let additional = [
            renamed.then_some(Difference::NAME),
            (!networks::connected(spec, held, |name| self.networks.get(name)?.id.as_deref())).then_some(Difference::NETWORKS),
            held.id.as_ref().is_some_and(|id| self.observed.pending_restart.contains(id)).then_some(Difference::PendingRestart),
            update.is_none().then_some(Difference::Field("HostConfig".into())),
        ];
        let reasons = spec.differences(held)?.into_iter().chain(additional.into_iter().flatten()).unique().collect::<Vec<_>>();
        let id = id_of(held)?.to_owned();
        if !reasons.is_empty() {
            return Ok(Change::Install(nev![Member { spec: spec.clone(), predecessor: Some(id), reasons }]));
        }
        let request = spec.request();
        let tested = request.healthcheck.as_ref().and_then(|health| health.test.as_deref()).or_else(|| held.config.as_ref()?.healthcheck.as_ref()?.test.as_deref());
        let probed = spec.probe.check.is_some() || tested.and_then(<[String]>::first).is_some_and(|word| word != "NONE");
        let update = update.filter(|body| body != &ContainerUpdateBody::default()).map(Box::new);
        let is_healthy = held.state.as_ref().and_then(|state| state.health.as_ref()?.status) == Some(HealthStatusEnum::HEALTHY);
        let run = match held.state.as_ref().and_then(|state| state.status) {
            _ if !spec.started => None,
            Some(ContainerStateStatusEnum::CREATED | ContainerStateStatusEnum::STOPPED | ContainerStateStatusEnum::EXITED) if !restores => Some(Run::Start),
            status => {
                let runs = *restores || matches!(status, Some(ContainerStateStatusEnum::RUNNING | ContainerStateStatusEnum::RESTARTING | ContainerStateStatusEnum::PAUSED));
                (runs && probed && !is_healthy && update.is_none()).then_some(Run::Probe)
            }
        };
        Ok(Change::Keep { id, spec: Box::new(spec.clone()), update, run })
    }

    fn steps(&self, set: &[ContainerSpec], standing: &BTreeMap<&str, Standing<'_>>) -> Result<Vec<Step>, DockerError> {
        let durable = set.iter().all(|spec| spec.project.owner.is_none() && !auto_removes(spec.body.host_config.as_ref()));
        set.iter().filter_map(|spec| Some((spec, standing.get(spec.name.as_str())?))).try_fold(Vec::<Step>::new(), |mut steps, (spec, standing)| {
            let change = self.compare(spec, standing)?;
            let needs = standing.settles.iter().map(|(name, _)| Resource::Replacement(name.clone())).chain(self.products(&change)).collect::<BTreeSet<_>>();
            match steps.pop_if(|last| durable && matches!(last.change, Change::Install(_))) {
                Some(last) => steps.extend(Step::joined([last, Step { change, needs }])),
                None => {
                    let previous = steps.iter().rfind(|step| !(step.change.starting().is_empty() || change.starting().is_empty()));
                    let ordered = previous.into_iter().flat_map(|step| step.change.resources()).collect();
                    steps.push(Step { change, needs: &needs | &ordered });
                }
            }
            Ok(steps)
        })
    }

    fn products(&self, change: &Change) -> BTreeSet<Resource> {
        let specs = change.starting();
        let images = specs.iter().filter(|_| matches!(change, Change::Install(_))).map(|spec| Resource::Image(spec.image.reference.clone()));
        let networks = specs.iter().flat_map(|spec| spec.networks()).map(|(name, _)| Resource::Network(name.clone()));
        let volumes = specs.iter().flat_map(|spec| spec.volumes()).map(|volume| Resource::Volume(volume.to_owned()));
        images.chain(networks.chain(volumes).filter(|resource| self.missing.contains_key(resource))).collect()
    }

    fn is_separate(&self, held: &ContainerInspectResponse) -> bool {
        self.observed.retain_others
            || held.id.as_ref().is_some_and(|id| self.observed.serving.contains(id))
            || [Label::Session, Label::Manager].into_iter().any(|label| self.project.namespace.value(labels(held), label).is_some())
    }

    fn orphans(&self, standing: &BTreeMap<&str, Standing<'_>>) -> Result<Vec<Step>, DockerError> {
        let settled = self.specs.iter().filter_map(|spec| self.transaction(&spec.name)).flat_map(|transaction| &transaction.records).map(|record| record.address.as_str()).collect::<BTreeSet<_>>();
        let taken = |held: &ContainerInspectResponse| standing.values().any(|standing| standing.held.is_some_and(|taken| taken.id == held.id));
        let orphans = self.ours.iter().filter(|&(name, held)| !(standing.contains_key(name) || settled.contains(name) || taken(held) || self.is_separate(held)));
        orphans.map(|(&name, held)| Ok(Step { change: Change::Remove { resource: Resource::Container(name.to_owned()), id: id_of(held)?.to_owned() }, .. })).collect()
    }

    fn released(&self, steps: &[Step], settles: &BTreeMap<String, Handover>) -> BTreeMap<String, Resource> {
        let departing = steps.iter().flat_map(|step| {
            let ids = match &step.change {
                Change::Remove { id, .. } => vec![id.clone()],
                Change::Install(members) => members.iter().filter_map(|member| member.predecessor.clone()).collect(),
                _ => Vec::new(),
            };
            ids.into_iter().map(|id| (id, step.change.resources().first().clone()))
        });
        let settled = settles.iter().filter_map(|(name, handover)| Some((name, *handover, self.transaction(name)?)));
        settled.flat_map(|(name, handover, transaction)| transaction.released(handover).map(|id| (id.to_owned(), Resource::Replacement(name.clone())))).chain(departing).collect()
    }

    fn occupants(&self, change: &Change, released: &BTreeMap<String, Resource>) -> BTreeSet<Resource> {
        let own = change.resources().into_iter().collect::<BTreeSet<_>>();
        let starting = change.starting().into_iter().filter(|spec| spec.started).map(|spec| Occupancy::from(&spec.body)).collect::<Vec<_>>();
        let leaving = self.ours.values().filter(|held| held.state.is_none() || is_active(held)).filter_map(|held| Some((held, released.get(held.id.as_deref()?)?)));
        leaving.filter(|(held, by)| !own.contains(by) && starting.iter().any(|next| next.conflicts(held))).map(|(_, by)| by.clone()).collect()
    }

    fn unused_networks(&self, steps: &[Step], released: &BTreeMap<String, Resource>) -> Result<Vec<Step>, DockerError> {
        let kept = |network: &str| self.observed.containers.iter().any(|held| !self.is_foreign_network(labels(held)) && self.is_separate(held) && attached(held).any(|held| held == network));
        let leaves = |id: &String| self.observed.containers.iter().any(|held| held.id.as_ref() == Some(id) && !self.is_foreign_network(labels(held)) && !self.is_separate(held));
        let unused =
            self.networks.iter().filter(|(name, held)| !(self.observed.retain_others || self.requests.contains_key(**name) || kept(name)) && self.members(held).into_iter().flatten().all(leaves));
        unused
            .map(|(&name, held)| {
                let id = held.id.clone().ok_or_else(|| DockerError::missing(name))?;
                let leaving = self.members(held).and_then(|members| members.iter().map(|member| released.get(member).cloned()).collect::<Option<BTreeSet<_>>>());
                let needs = leaving.unwrap_or_else(|| steps.iter().flat_map(|step| step.change.resources()).collect());
                Ok(Step { change: Change::Remove { resource: Resource::Network(name.to_owned()), id }, needs })
            })
            .collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn attached(held: &ContainerInspectResponse) -> impl Iterator<Item = &String> { held.network_settings.iter().flat_map(|settings| settings.networks.iter().flat_map(HashMap::keys)) }

fn ordered(steps: Vec<Step>) -> Vec<Step> {
    let producers = steps.iter().enumerate().flat_map(|(position, step)| step.change.resources().into_iter().map(move |resource| (resource, position))).collect::<BTreeMap<_, _>>();
    let needed = steps.iter().enumerate().flat_map(|(position, step)| step.needs.iter().filter_map(|need| producers.get(need)).map(move |&needed| (position, needed)));
    let mut graph = DiGraphMap::<usize, ()>::from_edges(needed);
    (0..steps.len()).for_each(|position| {
        graph.add_node(position);
    });
    let mut steps = steps.into_iter().map(Some).collect::<Vec<_>>();
    let components = tarjan_scc(&graph).into_iter().map(|positions| positions.into_iter().sorted().filter_map(|position| steps.get_mut(position)?.take()).collect::<Vec<_>>());
    components.filter_map(|mut members| if members.len() == 1 { members.pop() } else { Step::joined(members) }).collect()
}

impl Docker {
    pub async fn converge(&self, spec: &ContainerSpec) -> Result<String, NEVec<DockerError>> {
        let observed = Observation { retain_others: true, ..Box::pin(self.observe_project(&spec.project, BOUND)).await? };
        self.converge_from(spec, &observed).await
    }

    pub async fn converge_from(&self, spec: &ContainerSpec, observed: &Observation) -> Result<String, NEVec<DockerError>> {
        let plan = Plan::new(&spec.project, core::slice::from_ref(spec), &[], observed)?;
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

    async fn apply(&self, project: &Project, change: Change) -> Result<Vec<(Resource, String)>, NEVec<DockerError>> {
        let resources = change.resources();
        let ids = match change {
            Change::Pull(image) => vec![self.acquire(&image, None).await?.id.to_string()],
            Change::CreateNetwork(request) => vec![self.ensure_network(&project.namespace, *request).await?],
            Change::CreateVolume(request) => vec![self.ensure_volume(&project.namespace, *request).await?.name],
            Change::Install(members) => match members.first() {
                Member { spec, predecessor: None, .. } if members.len() == NonZero::<usize>::MIN && spec.uploads.is_empty() => {
                    let id = self.create(spec).await?;
                    self.start(spec, &id).await?;
                    vec![id]
                }
                _ => self.replace(members).await?,
            },
            Change::Keep { id, spec, update, run } => {
                if let Some(body) = update {
                    self.api().update_container(&id, *body).await.map_err(DockerError::from)?;
                }
                match run {
                    Some(Run::Start) => {
                        self.upload(&id, &spec.uploads).await?;
                        self.start(&spec, &id).await?;
                    }
                    Some(Run::Probe) => self.wait_ready(&spec, &id).await?,
                    None => (),
                }
                vec![id]
            }
            Change::Settle { name, handover } => {
                self.settle(project, &name, handover).await?;
                vec![name]
            }
            Change::Remove { resource: Resource::Network(name), id } => {
                self.remove_network(&name, &id).await?;
                vec![id]
            }
            Change::Remove { id, .. } => {
                self.stop_and_remove(&id).await?;
                vec![id]
            }
        };
        Ok(resources.into_iter().zip(ids).collect())
    }
}
