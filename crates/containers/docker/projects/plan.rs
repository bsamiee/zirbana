use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, ContainerStateStatusEnum, ContainerUpdateBody, HostConfig, Network, NetworkCreateRequest, VolumeCreateRequest};
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use petgraph::algo::tarjan_scc;
use petgraph::graphmap::DiGraphMap;
use zirbana_registry::PinnedImage;

use crate::client::Docker;
use crate::containers::comparison::{Difference, live_update};
use crate::containers::{ContainerSpec, auto_removes, id_of, is_active, is_completed, is_running, labels, name_of};
use crate::errors::{Conflict, ConflictOwner, DockerError, unclaimed};
use crate::networks;
use crate::projects::replacement::{Handover, Member, Occupancy, Settlement, Transaction, Transactions};
use crate::projects::{Label, Observation, Project};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Resource {
    Container(String),
    Image(String),
    Network(String),
    Replacement(String),
    Volume(String),
}

impl fmt::Display for Resource {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Container(name) => write!(out, "container `{name}`"),
            Self::Image(reference) => write!(out, "image `{reference}`"),
            Self::Network(name) => write!(out, "network `{name}`"),
            Self::Replacement(name) => write!(out, "the replacement of container `{name}`"),
            Self::Volume(name) => write!(out, "volume `{name}`"),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Change {
    Pull(PinnedImage),
    CreateNetwork(Box<NetworkCreateRequest>),
    RemoveNetwork { name: String, id: String },
    CreateVolume { name: String, body: Box<VolumeCreateRequest> },
    Settle { name: String, handover: Handover },
    Create(Box<ContainerSpec>),
    Replace(NEVec<Member>),
    Start { id: String, spec: Box<ContainerSpec>, update: Option<Box<ContainerUpdateBody>> },
    Update { name: String, id: String, body: Box<ContainerUpdateBody> },
    Probe { id: String, spec: Box<ContainerSpec> },
    Unchanged { name: String, id: String },
    Remove { name: String, id: String },
}

impl Change {
    #[must_use]
    pub fn resources(&self) -> NEVec<Resource> {
        match self {
            Self::Pull(image) => nev![Resource::Image(image.reference.clone())],
            Self::CreateNetwork(request) => nev![Resource::Network(request.name.clone())],
            Self::RemoveNetwork { name, .. } => nev![Resource::Network(name.clone())],
            Self::CreateVolume { name, .. } => nev![Resource::Volume(name.clone())],
            Self::Settle { name, .. } => nev![Resource::Replacement(name.clone())],
            Self::Create(spec) | Self::Start { spec, .. } | Self::Probe { spec, .. } => nev![Resource::Container(spec.name.clone())],
            Self::Replace(members) =>
                NEVec::from((Resource::Container(members.first().spec.name.clone()), members.iter().skip(1).map(|member| Resource::Container(member.spec.name.clone())).collect())),
            Self::Update { name, .. } | Self::Unchanged { name, .. } | Self::Remove { name, .. } => nev![Resource::Container(name.clone())],
        }
    }

    fn specs(&self) -> Vec<&ContainerSpec> {
        match self {
            Self::Create(spec) | Self::Start { spec, .. } | Self::Probe { spec, .. } => vec![spec],
            Self::Replace(members) => members.iter().map(|member| &member.spec).collect(),
            _ => Vec::new(),
        }
    }

    fn into_members(self) -> Vec<Member> {
        match self {
            Self::Create(spec) => vec![Member { spec: *spec, .. }],
            Self::Replace(members) => members.into(),
            Self::Start { id, spec, .. } | Self::Probe { id, spec } => vec![Member { spec: *spec, predecessor: Some(id), reasons: vec![Difference::Dependency] }],
            _ => Vec::new(),
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct Step {
    pub change: Change,
    pub needs: BTreeSet<Resource>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub steps: Vec<Step>,
}

impl Plan {
    pub fn new(project: &Project, containers: &[ContainerSpec], sets: &[NEVec<ContainerSpec>], observed: &Observation) -> Result<Self, DockerError> {
        let index = Index::new(project, containers.iter().chain(sets.iter().flatten()).collect(), observed);
        unclaimed(index.conflicts())?;
        let standing = index.specs.iter().map(|spec| Ok((spec.name.as_str(), index.standing(spec)?))).collect::<Result<BTreeMap<_, _>, DockerError>>()?;
        let handovers = standing.values().filter_map(|standing| standing.settles.as_ref()).cloned().collect::<BTreeMap<_, _>>();
        let mut steps = index.orphans(&handovers)?;
        for set in containers.iter().map(core::slice::from_ref).chain(sets.iter().map(|set| set.as_ref().as_slice())) {
            steps.extend(index.steps(set, &standing)?);
        }
        let released = index.released(&steps, &handovers);
        let waits = steps.iter().map(|step| (index.occupants(&step.change, &released), index.products(&step.change))).collect::<Vec<_>>();
        for (occupants, products) in &waits {
            let leaving = steps.iter_mut().filter(|step| matches!(&step.change, Change::Remove { name, .. } if occupants.contains(&Resource::Container(name.clone()))));
            leaving.for_each(|step| step.needs.extend(products.clone()));
        }
        steps.iter_mut().zip(waits).for_each(|(step, (occupants, _))| step.needs.extend(occupants));
        steps.extend(index.unused_networks(&steps, &released)?);
        let alone = |change| Step { change, needs: BTreeSet::new() };
        steps.extend(handovers.into_iter().map(|(name, handover)| alone(Change::Settle { name, handover })));
        steps.extend(index.missing_networks().chain(index.missing_volumes()).map(alone));
        let installed = steps.iter().filter(|step| matches!(step.change, Change::Create(_) | Change::Replace(_))).flat_map(|step| step.change.specs()).map(|spec| spec.image.clone());
        steps.extend(installed.unique_by(|image| image.reference.clone()).collect::<Vec<_>>().into_iter().map(Change::Pull).map(alone));
        Ok(Self { steps: ordered(steps) })
    }

    pub fn changes(&self) -> impl Iterator<Item = &Change> { self.steps.iter().map(|step| &step.change) }

    pub async fn execute<E>(self, bound: NonZero<usize>, apply: impl AsyncFn(Change) -> Result<Vec<(Resource, String)>, NEVec<E>>) -> Result<BTreeMap<Resource, String>, NEVec<E>> {
        let Self { steps: mut waiting } = self;
        let (mut running, mut completed, mut failures) = (FuturesUnordered::new(), BTreeMap::new(), Vec::new());
        loop {
            let free = bound.get().saturating_sub(running.len());
            let ready = waiting.extract_if(.., |step| step.needs.iter().all(|need| completed.contains_key(need))).take(free).collect::<Vec<_>>();
            running.extend(ready.into_iter().map(|step| apply(step.change)));
            match running.next().await {
                Some(Ok(outputs)) => completed.extend(outputs),
                Some(Err(faults)) => failures.extend(faults),
                None => break NEVec::try_from_vec(failures).map_or(Ok(completed), Err),
            }
        }
    }
}

struct Standing<'plan> {
    held: Option<&'plan ContainerInspectResponse>,
    restores: bool,
    renamed: bool,
    settles: Option<(String, Handover)>,
}

struct Index<'plan> {
    project: &'plan Project,
    observed: &'plan Observation,
    names: BTreeSet<&'plan str>,
    home: Option<&'plan str>,
    requests: BTreeMap<String, NetworkCreateRequest>,
    networks: BTreeMap<&'plan str, &'plan Network>,
    ours: BTreeMap<&'plan str, &'plan ContainerInspectResponse>,
    transactions: Transactions<'plan>,
    specs: Vec<&'plan ContainerSpec>,
}

impl<'plan> Index<'plan> {
    fn new(project: &'plan Project, specs: Vec<&'plan ContainerSpec>, observed: &'plan Observation) -> Self {
        let mut index = Self {
            project,
            observed,
            names: specs.iter().map(|spec| spec.name.as_str()).collect(),
            home: specs.iter().find_map(|spec| Some(spec.project.owner.as_ref()?.home.as_str())),
            requests: networks::requested(project, specs.iter().copied()),
            networks: BTreeMap::new(),
            ours: BTreeMap::new(),
            transactions: Transactions::default(),
            specs,
        };
        index.networks = observed.networks.iter().filter(|held| !index.is_foreign_network(held.labels.as_ref())).filter_map(|held| Some((held.name.as_deref()?, held))).collect();
        index.ours = observed.containers.iter().filter(|held| !index.is_foreign(labels(held))).filter_map(|held| Some((name_of(held)?, held))).collect();
        index.transactions = Transactions::read(project, index.ours.iter().map(|(&address, held)| (address, held.id.as_deref(), labels(held))));
        index
    }

    fn is_outside(&self, labels: Option<&HashMap<String, String>>, home: Option<&str>) -> bool {
        let scoped = !self.specs.is_empty() || self.observed.home.is_some();
        !self.project.owns(labels) || scoped && self.project.label(labels, Label::Home).is_some_and(|held| Some(held) != home)
    }

    fn is_foreign(&self, labels: Option<&HashMap<String, String>>) -> bool { self.is_outside(labels, self.home) }

    fn is_foreign_network(&self, labels: Option<&HashMap<String, String>>) -> bool { self.is_outside(labels, self.observed.home.as_deref().or(self.home)) }

    fn volumes(&self) -> impl Iterator<Item = (&'plan str, &'plan ContainerSpec)> { self.specs.iter().flat_map(|spec| spec.volumes().map(move |volume| (volume, *spec))) }

    fn foreign_members(&self, network: &Network) -> impl Iterator<Item = &'plan String> {
        let members = network.id.as_ref().and_then(|id| self.observed.network_members.get(id)).into_iter().flatten();
        members.filter(|id| !self.observed.containers.iter().any(|held| held.id.as_ref() == Some(*id) && !self.is_foreign_network(labels(held))))
    }

    // --- [CONFLICTS]

    fn conflicts(&self) -> Vec<Conflict> {
        let short = |id: Option<&String>| id.map(|held| held.get(..12).unwrap_or(held).to_owned());
        let managers = self.specs.iter().map(|spec| (spec.name.as_str(), self.project.label(spec.body.labels.as_ref(), Label::Manager))).collect::<HashMap<_, _>>();
        let unavailable = |name: &str, labels: Option<&HashMap<String, String>>| self.is_foreign(labels) || self.project.label(labels, Label::Manager) != managers.get(name).copied().flatten();
        let listed = self.observed.listed.iter().flat_map(|held| held.names.iter().flatten().map(move |name| (name.trim_start_matches('/'), held))).collect::<HashMap<_, _>>();
        let inspected = self.observed.containers.iter().filter_map(|held| Some((name_of(held)?, held))).collect::<HashMap<_, _>>();
        let containers = self.names.iter().filter_map(|&name| {
            let taken = listed.get(name).filter(|held| unavailable(name, held.labels.as_ref())).map(|held| short(held.id.as_ref()));
            let taken = taken.or_else(|| inspected.get(name).filter(|held| unavailable(name, labels(held))).map(|held| short(held.id.as_ref())));
            taken.map(|id| (name.to_owned(), ConflictOwner::Container(id)))
        });
        let foreign = self.observed.networks.iter().filter(|held| self.is_foreign_network(held.labels.as_ref()));
        let foreign_names = foreign.clone().filter_map(|held| held.name.as_deref()).collect::<BTreeSet<_>>();
        let taken = foreign.filter_map(|held| Some((held.name.clone().filter(|name| self.requests.contains_key(name))?, ConflictOwner::Network(short(held.id.as_ref())))));
        let requested = self.requests.iter().filter_map(|(name, request)| Some((name, request, *self.networks.get(name.as_str())?)));
        let endpoints = requested.clone().flat_map(|(name, _, held)| self.foreign_members(held).map(move |id| (name.clone(), ConflictOwner::ForeignEndpoint(id.clone()))));
        let settings = requested.filter_map(|(name, request, held)| {
            let labelled = self.project.namespace.admits(request.labels.as_ref(), held.labels.as_ref());
            let fields = networks::conflicting(request, held).unwrap_or_default().into_iter().chain((!labelled).then(|| "Labels".to_owned())).collect();
            NEVec::try_from_vec(fields).map(|fields| (name.clone(), ConflictOwner::NetworkSettings(fields)))
        });
        let attachments = self.names.iter().filter_map(|&name| Some((name, self.ours.get(name)?.network_settings.as_ref()?.networks.as_ref()?))).flat_map(|(container, attached)| {
            attached
                .keys()
                .filter(|network| foreign_names.contains(network.as_str()) && !self.requests.contains_key(network.as_str()))
                .map(move |network| (network.clone(), ConflictOwner::ForeignNetwork { container: container.to_owned() }))
        });
        let volumes = self
            .volumes()
            .filter(|&(volume, spec)| self.observed.volumes.iter().find(|held| held.name == volume).is_some_and(|held| self.is_foreign(Some(&held.labels)) || !spec.owns_volume(&held.labels)));
        let volumes = volumes.map(|(volume, _)| volume).unique().map(|volume| (volume.to_owned(), ConflictOwner::Volume));
        containers.chain(taken).chain(endpoints).chain(settings).chain(attachments).chain(volumes).map(|(name, owner)| Conflict { name, owner }).collect()
    }

    // --- [CONTAINERS]

    fn standing(&self, spec: &ContainerSpec) -> Result<Standing<'plan>, DockerError> {
        let named = self.ours.get(spec.name.as_str()).copied();
        let former = || spec.replaces.as_ref().and_then(|former| self.ours.iter().find(|(name, held)| *name == former || held.id.as_ref() == Some(former))).map(|(_, held)| *held);
        let settled = |held: Option<_>, restores, settles| {
            let previous = held.is_none().then(former).flatten();
            Standing { held: held.or(previous), restores, renamed: previous.is_some(), settles }
        };
        let Some(transaction) = self.transactions.of(&spec.name)? else { return Ok(settled(named, false, None)) };
        let handover = match transaction.settlement {
            Settlement::Kept if !matches!(self.compare(spec, &settled(named, false, None))?, Change::Create(_) | Change::Replace(_)) => return Ok(settled(named, false, None)),
            Settlement::Kept => transaction.superseded(&self.observed.serving, spec.retention, named.is_some_and(|held| is_running(held) || is_completed(held)))?,
            Settlement::Commit | Settlement::Finish | Settlement::Restore => Handover::Resume,
        };
        let holder = transaction.holder(&spec.name, handover);
        let settles = transaction.name().map(|name| (name.to_owned(), handover));
        Ok(settled(holder.and_then(|(address, _)| self.ours.get(address).copied()), holder.is_some_and(|(_, running)| running), settles))
    }

    fn compare(&self, spec: &ContainerSpec, Standing { held, restores, renamed, .. }: &Standing<'_>) -> Result<Change, DockerError> {
        let Some(held) = held else { return Ok(Change::Create(Box::new(spec.clone()))) };
        let unset = HostConfig::default();
        let update = live_update(spec.body.host_config.as_ref().unwrap_or(&unset), held.host_config.as_ref().unwrap_or(&unset))?;
        let additional = [
            renamed.then_some(Difference::NAME),
            (!networks::connected(spec, held, |name| self.networks.get(name)?.id.as_deref())).then_some(Difference::NETWORKS),
            held.id.as_ref().is_some_and(|id| self.observed.pending_restart.contains(id)).then_some(Difference::PendingRestart),
            update.is_none().then_some(Difference::Field("HostConfig".into())),
        ];
        let reasons = spec.differences(held)?.into_iter().chain(additional.into_iter().flatten()).unique().collect::<Vec<_>>();
        let status = held.state.as_ref().and_then(|state| state.status);
        let stopped = matches!(status, Some(ContainerStateStatusEnum::CREATED | ContainerStateStatusEnum::STOPPED | ContainerStateStatusEnum::EXITED));
        let running = matches!(status, Some(ContainerStateStatusEnum::RUNNING | ContainerStateStatusEnum::RESTARTING | ContainerStateStatusEnum::PAUSED));
        let request = spec.request();
        let tested = request.healthcheck.as_ref().and_then(|health| health.test.as_deref()).or_else(|| held.config.as_ref()?.healthcheck.as_ref()?.test.as_deref());
        let probed = spec.probe.check.is_some() || tested.and_then(<[String]>::first).is_some_and(|word| word != "NONE");
        let (id, name, boxed) = (id_of(held)?.to_owned(), || spec.name.clone(), || Box::new(spec.clone()));
        let update = update.filter(|body| body != &ContainerUpdateBody::default()).map(Box::new);
        Ok(match (reasons.as_slice(), update) {
            ([_, ..], _) => Change::Replace(nev![Member { spec: spec.clone(), predecessor: Some(id), reasons }]),
            ([], update) if !restores && spec.started && stopped => Change::Start { id, spec: boxed(), update },
            ([], Some(body)) => Change::Update { name: name(), id, body },
            ([], None) if spec.started && (*restores || running) && probed => Change::Probe { id, spec: boxed() },
            ([], None) => Change::Unchanged { name: name(), id },
        })
    }

    fn steps(&self, set: &[ContainerSpec], standing: &BTreeMap<&str, Standing<'_>>) -> Result<Vec<Step>, DockerError> {
        let durable = set.iter().all(|spec| spec.project.owner.is_none() && !auto_removes(spec.body.host_config.as_ref()));
        set.iter().filter_map(|spec| Some((spec, standing.get(spec.name.as_str())?))).try_fold(Vec::<Step>::new(), |mut steps, (spec, standing)| {
            let change = self.compare(spec, standing)?;
            let needs = standing.settles.iter().map(|(name, _)| Resource::Replacement(name.clone())).chain(self.products(&change)).collect::<BTreeSet<_>>();
            match (steps.last_mut(), change) {
                (Some(Step { change: Change::Replace(members), needs: waits }), change) if durable => {
                    let joining = change.into_members();
                    let dependent = joining.is_empty().then(|| Member { spec: spec.clone(), predecessor: standing.held.and_then(|held| held.id.clone()), reasons: vec![Difference::Dependency] });
                    members.extend(joining.into_iter().chain(dependent));
                    waits.extend(needs.into_iter().chain([Resource::Image(spec.image.reference.clone())]));
                }
                (_, change) => {
                    let previous = steps.iter().rev().find(|step| !matches!(step.change, Change::Unchanged { .. } | Change::Update { .. })).map(|step| step.change.resources());
                    let ordered = previous.into_iter().flatten().filter(|_| !change.specs().is_empty()).collect::<BTreeSet<_>>();
                    steps.push(Step { change, needs: &needs | &ordered });
                }
            }
            Ok(steps)
        })
    }

    fn products(&self, change: &Change) -> BTreeSet<Resource> {
        let installs = matches!(change, Change::Create(_) | Change::Replace(_));
        let specs = change.specs();
        let images = specs.iter().filter(|_| installs).map(|spec| Resource::Image(spec.image.reference.clone()));
        let networks = specs.iter().flat_map(|spec| spec.networks()).map(|(name, _)| name).filter(|name| !self.networks.contains_key(name.as_str())).map(|name| Resource::Network(name.clone()));
        let volumes = specs.iter().flat_map(|spec| spec.volumes()).filter(|volume| self.volume(volume).is_none()).map(|volume| Resource::Volume(volume.to_owned()));
        images.chain(networks).chain(volumes).collect()
    }

    fn is_separate(&self, held: &ContainerInspectResponse) -> bool {
        self.observed.retain_others
            || held.id.as_ref().is_some_and(|id| self.observed.serving.contains(id))
            || [Label::Session, Label::Manager].into_iter().any(|label| self.project.label(labels(held), label).is_some())
    }

    fn orphans(&self, settles: &BTreeMap<String, Handover>) -> Result<Vec<Step>, DockerError> {
        let kept = self.names.iter().copied().chain(settles.keys().map(String::as_str)).map(|name| self.transactions.of(name)).collect::<Result<Vec<_>, _>>()?;
        let kept = kept.into_iter().flatten().flat_map(Transaction::addresses).collect::<BTreeSet<_>>();
        let replaced = self.specs.iter().filter_map(|spec| spec.replaces.as_deref()).collect::<BTreeSet<_>>();
        let taken =
            |name: &str, held: &ContainerInspectResponse| self.names.contains(name) || kept.contains(name) || replaced.contains(name) || held.id.as_deref().is_some_and(|id| replaced.contains(id));
        let orphans = self.ours.iter().filter(|&(name, held)| !taken(name, held) && !self.is_separate(held));
        orphans.map(|(&name, held)| Ok(Step { change: Change::Remove { name: name.to_owned(), id: id_of(held)?.to_owned() }, needs: BTreeSet::new() })).collect()
    }

    fn released(&self, steps: &[Step], settles: &BTreeMap<String, Handover>) -> BTreeMap<String, Resource> {
        let departing = steps.iter().flat_map(|step| match &step.change {
            Change::Remove { name, id } => vec![(id.clone(), Resource::Container(name.clone()))],
            Change::Replace(members) => {
                let first = Resource::Container(members.first().spec.name.clone());
                members.iter().filter_map(|member| member.predecessor.clone()).map(|id| (id, first.clone())).collect()
            }
            _ => Vec::new(),
        });
        let settled = settles.iter().filter_map(|(name, handover)| Some((name, *handover, self.transactions.of(name).ok().flatten()?)));
        settled.flat_map(|(name, handover, transaction)| transaction.released(handover).map(|id| (id.to_owned(), Resource::Replacement(name.clone())))).chain(departing).collect()
    }

    fn occupants(&self, change: &Change, released: &BTreeMap<String, Resource>) -> BTreeSet<Resource> {
        let own = change.resources().into_iter().collect::<BTreeSet<_>>();
        let starting = change.specs().into_iter().filter(|spec| spec.started).map(|spec| Occupancy::from(&spec.body)).collect::<Vec<_>>();
        let leaving = self.ours.values().filter(|held| held.state.is_none() || is_active(held)).filter_map(|held| Some((held, released.get(held.id.as_deref()?)?)));
        leaving.filter(|(held, by)| !own.contains(by) && starting.iter().any(|next| next.conflicts(held))).map(|(_, by)| by.clone()).collect()
    }

    // --- [NETWORKS]

    fn volume(&self, name: &str) -> Option<&'plan bollard::models::Volume> { self.observed.volumes.iter().find(|held| held.name == name) }

    fn missing_networks(&self) -> impl Iterator<Item = Change> {
        self.requests.iter().filter(|(name, _)| !self.networks.contains_key(name.as_str())).map(|(_, request)| Change::CreateNetwork(Box::new(request.clone())))
    }

    fn missing_volumes(&self) -> impl Iterator<Item = Change> {
        self.volumes().filter(|(volume, _)| self.volume(volume).is_none()).unique_by(|(volume, _)| *volume).map(|(volume, spec)| {
            let labels = self.project.labels().into_iter().chain([(self.project.namespace.key(Label::Name), spec.identity.clone())]).collect();
            Change::CreateVolume { name: volume.to_owned(), body: Box::new(VolumeCreateRequest { labels: Some(labels), ..VolumeCreateRequest::default() }) }
        })
    }

    fn unused_networks(&self, steps: &[Step], released: &BTreeMap<String, Resource>) -> Result<Vec<Step>, DockerError> {
        let separate = self.observed.containers.iter().filter(|held| !self.is_foreign_network(labels(held)) && self.is_separate(held)).collect::<Vec<_>>();
        let attached = separate.iter().flat_map(|held| held.network_settings.iter().flat_map(|settings| settings.networks.iter().flat_map(HashMap::keys))).collect::<BTreeSet<_>>();
        let members = |network: &Network| network.id.as_ref().and_then(|id| self.observed.network_members.get(id));
        let used = |network: &Network| self.foreign_members(network).next().is_some() || members(network).into_iter().flatten().any(|id| separate.iter().any(|held| held.id.as_ref() == Some(id)));
        self.networks
            .iter()
            .filter(|&(name, network)| !self.observed.retain_others && !self.requests.contains_key(*name) && !attached.iter().any(|held| held == name) && !used(network))
            .map(|(&name, held)| {
                let id = held.id.clone().ok_or_else(|| DockerError::missing(name))?;
                let leaving = members(held).and_then(|members| members.iter().map(|member| released.get(member).cloned()).collect::<Option<BTreeSet<_>>>());
                let needs = leaving.unwrap_or_else(|| steps.iter().flat_map(|step| step.change.resources()).collect());
                Ok(Step { change: Change::RemoveNetwork { name: name.to_owned(), id }, needs })
            })
            .collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn ordered(steps: Vec<Step>) -> Vec<Step> {
    let producers = steps.iter().enumerate().flat_map(|(position, step)| step.change.resources().into_iter().map(move |resource| (resource, position))).collect::<BTreeMap<_, _>>();
    let mut graph =
        DiGraphMap::<usize, ()>::from_edges(steps.iter().enumerate().flat_map(|(position, step)| step.needs.iter().filter_map(|need| producers.get(need)).map(move |&needed| (position, needed))));
    (0..steps.len()).for_each(|position| {
        graph.add_node(position);
    });
    let components = tarjan_scc(&graph);
    let mut steps = steps.into_iter().map(Some).collect::<Vec<_>>();
    components
        .into_iter()
        .filter_map(|positions| {
            let mut members = positions.into_iter().sorted().filter_map(|position| steps.get_mut(position)?.take()).collect::<Vec<_>>();
            match members.len() {
                0 | 1 => members.pop(),
                _ => joined(members),
            }
        })
        .collect()
}

fn joined(steps: Vec<Step>) -> Option<Step> {
    let own = steps.iter().flat_map(|step| step.change.resources()).collect::<BTreeSet<_>>();
    let needs = steps.iter().flat_map(|step| &step.needs).filter(|need| !own.contains(need)).cloned().collect();
    let members = steps.into_iter().flat_map(|step| step.change.into_members());
    Some(Step { change: Change::Replace(NEVec::try_from_vec(members.collect())?), needs })
}

impl Docker {
    pub async fn converge(&self, spec: &ContainerSpec) -> Result<String, NEVec<DockerError>> {
        const BOUND: NonZero<usize> = NonZero::new(8).unwrap();
        let project = &spec.project;
        let observed = Observation { retain_others: true, ..Box::pin(self.observe_project(project, BOUND)).await? };
        let plan = Plan::new(project, core::slice::from_ref(spec), &[], &observed)?;
        let mut applied = Box::pin(self.apply_plan(project, plan, BOUND)).await?;
        Ok(applied.remove(&Resource::Container(spec.name.clone())).ok_or_else(|| DockerError::missing(&spec.name))?)
    }

    pub async fn apply_plan(&self, project: &Project, plan: Plan, bound: NonZero<usize>) -> Result<BTreeMap<Resource, String>, NEVec<DockerError>> {
        plan.execute(bound, async |change| Box::pin(self.apply(project, change)).await).await
    }

    pub async fn apply(&self, project: &Project, change: Change) -> Result<Vec<(Resource, String)>, NEVec<DockerError>> {
        let resources = change.resources();
        let identities = match change {
            Change::Pull(image) => vec![self.acquire(&image, None).await?.id.to_string()],
            Change::CreateNetwork(request) => vec![self.ensure_network(&project.namespace, *request).await?],
            Change::RemoveNetwork { name, id } => {
                self.remove_network(&name, &id).await?;
                vec![id]
            }
            Change::CreateVolume { name, body } => vec![self.ensure_volume(&project.namespace, VolumeCreateRequest { name: Some(name), ..*body }).await?.name],
            Change::Settle { name, handover } => {
                self.settle(project, &name, handover).await?;
                vec![name]
            }
            Change::Create(spec) if spec.uploads.is_empty() => {
                let id = self.create(&spec).await?;
                self.start(&spec, &id).await?;
                vec![id]
            }
            Change::Create(spec) => self.replace(nev![Member { spec: *spec, .. }]).await?,
            Change::Replace(members) => self.replace(members).await?,
            Change::Start { id, spec, update } => {
                if let Some(body) = update {
                    self.update(&id, *body).await?;
                }
                self.upload(&id, &spec.uploads).await?;
                self.start(&spec, &id).await?;
                vec![id]
            }
            Change::Update { id, body, .. } => {
                self.update(&id, *body).await?;
                vec![id]
            }
            Change::Probe { id, spec } => {
                self.wait_ready(&spec, &id).await?;
                vec![id]
            }
            Change::Unchanged { id, .. } => vec![id],
            Change::Remove { id, .. } => {
                self.stop_and_remove(&id).await?;
                vec![id]
            }
        };
        Ok(resources.into_iter().zip(identities).collect())
    }
}
