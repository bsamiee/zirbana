use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use bollard::models::{ContainerInspectResponse, ContainerStateStatusEnum, ContainerUpdateBody, HostConfig, ImageInspect, Network, NetworkCreateRequest, PortMap, VolumeCreateRequest};
use bollard::query_parameters::InspectImageOptions;
use futures::future;
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use zirbana_registry::{PinnedImage, RegistryError};

use crate::client::Docker;
use crate::containers::comparison::{Difference, live_update};
use crate::containers::health::probe_image;
use crate::containers::{ContainerSpec, id_of, labels, name_of, owns_volume, ports, volume_mounts};
use crate::errors::{Conflict, ConflictOwner, DockerError, found};
use crate::networks;
use crate::projects::replacement::{ServiceSet, Transactions};
use crate::projects::{Label, Observation, Project};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Resource {
    Container(String),
    Network(String),
    Volume(String),
}

#[derive(Debug, PartialEq)]
pub enum Change {
    CreateNetwork(Box<NetworkCreateRequest>),
    RemoveNetwork { name: String, id: String },
    CreateVolume { name: String, body: Box<VolumeCreateRequest> },
    Create(Box<ContainerSpec>),
    Replace(ServiceSet),
    Recreate { id: String, spec: Box<ContainerSpec>, reasons: NEVec<Difference> },
    Start { id: String, spec: Box<ContainerSpec>, update: Option<Box<ContainerUpdateBody>> },
    Update { name: String, id: String, body: Box<ContainerUpdateBody> },
    Probe { id: String, spec: Box<ContainerSpec> },
    Unchanged { name: String },
    Remove { name: String, id: String },
}

impl Change {
    #[must_use]
    pub fn resource(&self) -> Resource {
        match self {
            Self::CreateNetwork(request) => Resource::Network(request.name.clone()),
            Self::RemoveNetwork { name, .. } => Resource::Network(name.clone()),
            Self::CreateVolume { name, .. } => Resource::Volume(name.clone()),
            Self::Replace(set) => Resource::Container(set.name().to_owned()),
            Self::Create(spec) | Self::Recreate { spec, .. } | Self::Start { spec, .. } | Self::Probe { spec, .. } => Resource::Container(spec.name.clone()),
            Self::Update { name, .. } | Self::Unchanged { name } | Self::Remove { name, .. } => Resource::Container(name.clone()),
        }
    }

    #[must_use]
    pub fn members(&self) -> &[Self] {
        match self {
            Self::Replace(set) => set.members(),
            other => slice::from_ref(other),
        }
    }

    pub(crate) const fn installs(&self) -> Option<&ContainerSpec> {
        match self {
            Self::Create(spec) | Self::Recreate { spec, .. } => Some(spec),
            _ => None,
        }
    }

    pub(crate) fn needs_probe_image(&self) -> bool {
        match self {
            Self::Create(spec) | Self::Recreate { spec, .. } | Self::Start { spec, .. } => spec.started && spec.probe.runs_in_helper(),
            Self::Probe { spec, .. } => spec.probe.runs_in_helper(),
            _ => false,
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Dependencies {
    pub previous: BTreeMap<String, String>,
    pub ports: BTreeMap<String, BTreeSet<String>>,
    pub networks: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub create: Vec<Change>,
    pub levels: Vec<Vec<Change>>,
    pub remove: Vec<Change>,
    pub dependencies: Dependencies,
}

impl Plan {
    pub fn new(project: &Project, containers: &[ContainerSpec], sets: &[NEVec<ContainerSpec>], observed: &Observation) -> Result<Self, DockerError> {
        let index = Index::new(project, containers.iter().chain(sets.iter().flatten()).collect(), observed);
        let conflicts = index.conflicts();
        NEVec::try_from_vec(conflicts).map_or(Ok(()), |conflicts| Err(DockerError::Conflict(conflicts)))?;
        let mut changes = Vec::new();
        let mut previous = BTreeMap::new();
        for spec in containers {
            changes.push(match index.transactions.interrupted(&spec.name)? {
                Some(_) => index.set(&nev![spec])?,
                None => index.compare(spec, index.ours.get(spec.name.as_str()).copied(), false)?,
            });
        }
        for set in sets {
            let members = NEVec::from((set.first(), set.iter().skip(1).collect()));
            let interrupted = index.transactions.interrupted(&set.first().name)?.is_some();
            let actions = index.actions(&members, false)?;
            let durable = set.iter().all(|spec| spec.project.owner.is_none() && !spec.auto_removes());
            let initial = actions.iter().all(|change| matches!(change, Change::Create(_)));
            let replaces = set.len().get() > 1 && actions.iter().any(|change| matches!(change, Change::Recreate { .. }));
            if interrupted || durable && (initial || replaces) {
                changes.push(index.set(&members)?);
            } else {
                previous.extend(set.iter().tuple_windows().map(|(earlier, later)| (later.name.clone(), earlier.name.clone())));
                changes.extend(actions);
            }
        }
        let orphans = index.orphans()?;
        let departing = index.departing(&changes, &orphans);
        let remove = index.unused_networks()?;
        let networks = remove
            .iter()
            .filter_map(|change| match change {
                Change::RemoveNetwork { name, id } => {
                    let members = observed.network_members.get(id)?.iter().map(|member| departing.get(member.as_str()).cloned()).collect::<Option<_>>()?;
                    Some((name.clone(), members))
                }
                _ => None,
            })
            .collect();
        let dependencies = Dependencies { previous, ports: index.port_holders(&changes, &departing), networks };
        let create = index.missing_networks().chain(index.missing_volumes()).chain(orphans).collect();
        Ok(Self { create, levels: levels(changes, &dependencies)?, remove, dependencies })
    }

    pub fn images<'image>(&self, images: impl IntoIterator<Item = &'image PinnedImage>) -> Result<Vec<PinnedImage>, RegistryError> {
        let members = self.levels.iter().flatten().flat_map(Change::members);
        let probe = members.clone().any(Change::needs_probe_image).then(probe_image).transpose()?;
        let used = members.filter_map(Change::installs).map(|spec| (spec.image.name.as_str(), &spec.image.digest)).collect::<HashSet<_>>();
        let chosen = images.into_iter().filter(|image| used.contains(&(image.reference.as_str(), &image.digest))).cloned();
        let ordered = chosen.chain(probe).sorted_by(|left, right| (&left.reference, left.digest.as_ref()).cmp(&(&right.reference, right.digest.as_ref())));
        Ok(ordered.dedup_by(|left, right| (&left.reference, &left.digest) == (&right.reference, &right.digest)).collect())
    }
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
        index.transactions = Transactions::read(project, index.ours.iter().map(|(&address, held)| (address, labels(held))));
        index
    }

    fn is_outside(&self, labels: Option<&HashMap<String, String>>, home: Option<&str>) -> bool {
        let scoped = !self.specs.is_empty() || self.observed.home.is_some();
        !self.project.owns(labels) || scoped && self.project.label(labels, Label::Home).is_some_and(|held| Some(held) != home)
    }

    fn is_foreign(&self, labels: Option<&HashMap<String, String>>) -> bool { self.is_outside(labels, self.home) }

    fn is_foreign_network(&self, labels: Option<&HashMap<String, String>>) -> bool { self.is_outside(labels, self.observed.home.as_deref().or(self.home)) }

    fn volumes(&self) -> impl Iterator<Item = (&'plan str, &'plan ContainerSpec)> {
        self.specs.iter().flat_map(|spec| volume_mounts(&spec.body).filter_map(|mount| mount.source.as_deref()).map(move |volume| (volume, *spec)))
    }

    fn foreign_members(&self, network: &Network) -> impl Iterator<Item = &'plan String> {
        let members = network.id.as_ref().and_then(|id| self.observed.network_members.get(id)).into_iter().flatten();
        members.filter(|id| !self.observed.containers.iter().any(|held| held.id.as_ref() == Some(*id) && !self.is_foreign_network(labels(held))))
    }

    // --- [CONFLICTS]

    fn conflicts(&self) -> Vec<Conflict> {
        let short = |id: Option<&String>| id.map(|held| held.get(..12).unwrap_or(held).to_owned());
        let unavailable = |labels: Option<&HashMap<String, String>>| self.is_foreign(labels) || self.project.label(labels, Label::Manager).is_some();
        let listed = self.observed.listed.iter().flat_map(|held| held.names.iter().flatten().map(move |name| (name.trim_start_matches('/'), held))).collect::<HashMap<_, _>>();
        let inspected = self.observed.containers.iter().filter_map(|held| Some((name_of(held)?, held))).collect::<HashMap<_, _>>();
        let containers = self.names.iter().filter_map(|&name| {
            let taken = listed.get(name).filter(|held| unavailable(held.labels.as_ref())).map(|held| short(held.id.as_ref()));
            let taken = taken.or_else(|| inspected.get(name).filter(|held| unavailable(labels(held))).map(|held| short(held.id.as_ref())));
            taken.map(|id| (name.to_owned(), ConflictOwner::Container(id)))
        });
        let foreign = self.observed.networks.iter().filter(|held| self.is_foreign_network(held.labels.as_ref()));
        let foreign_names = foreign.clone().filter_map(|held| held.name.as_deref()).collect::<BTreeSet<_>>();
        let taken = foreign.filter_map(|held| Some((held.name.clone().filter(|name| self.requests.contains_key(name))?, ConflictOwner::Network(short(held.id.as_ref())))));
        let requested = self.requests.iter().filter_map(|(name, request)| Some((name, request, *self.networks.get(name.as_str())?)));
        let endpoints = requested.clone().flat_map(|(name, _, held)| self.foreign_members(held).map(move |id| (name.clone(), ConflictOwner::ForeignEndpoint(id.clone()))));
        let settings = requested.filter_map(|(name, request, held)| {
            NEVec::try_from_vec(networks::incompatible(&self.project.namespace, request, held)).map(|settings| (name.clone(), ConflictOwner::NetworkSettings(settings)))
        });
        let attachments = self.names.iter().filter_map(|&name| Some((name, self.ours.get(name)?.network_settings.as_ref()?.networks.as_ref()?))).flat_map(|(container, attached)| {
            attached
                .keys()
                .filter(|network| foreign_names.contains(network.as_str()) && !self.requests.contains_key(network.as_str()))
                .map(move |network| (network.clone(), ConflictOwner::ForeignNetwork { container: container.to_owned() }))
        });
        let volumes = self
            .volumes()
            .filter(|&(volume, spec)| self.observed.volumes.iter().find(|held| held.name == volume).is_some_and(|held| self.is_foreign(Some(&held.labels)) || !owns_volume(spec, &held.labels)));
        let volumes = volumes.map(|(volume, _)| volume).unique().map(|volume| (volume.to_owned(), ConflictOwner::Volume));
        containers.chain(taken).chain(endpoints).chain(settings).chain(attachments).chain(volumes).map(|(name, owner)| Conflict { name, owner }).collect()
    }

    // --- [CONTAINERS]

    fn compare(&self, spec: &ContainerSpec, held: Option<&ContainerInspectResponse>, restoring: bool) -> Result<Change, DockerError> {
        let Some(held) = held else { return Ok(Change::Create(Box::new(spec.clone()))) };
        let image = held.image.as_ref().and_then(|id| self.observed.images.get(id));
        let connected = networks::connected(spec, held, |name| self.networks.get(name)?.id.as_deref());
        let restart = held.id.as_ref().is_some_and(|id| self.observed.pending_restart.contains(id));
        change(spec, held, image, [(!connected).then_some(Difference::NETWORKS), restart.then_some(Difference::PendingRestart)].into_iter().flatten(), restoring)
    }

    fn actions(&self, set: &NEVec<&ContainerSpec>, together: bool) -> Result<Vec<Change>, DockerError> {
        let interrupted = self.transactions.interrupted(&set.first().name)?;
        let holder = |spec: &ContainerSpec| match &interrupted {
            Some(transaction) => transaction.holder(&spec.name).and_then(|(address, running)| Some((*self.ours.get(address)?, running))),
            None => self.ours.get(spec.name.as_str()).map(|held| (*held, false)),
        };
        let mut replaced = false;
        set.iter()
            .map(|spec| {
                let current = holder(spec);
                let compared = self.compare(spec, current.map(|(held, _)| held), current.is_some_and(|(_, running)| running))?;
                let compared = match (compared, current) {
                    (changed @ (Change::Create(_) | Change::Recreate { .. }), _) | (changed, None) => changed,
                    (_, Some((held, _))) if together && replaced => Change::Recreate { id: id_of(held)?.to_owned(), spec: Box::new((*spec).clone()), reasons: nev![Difference::Dependency] },
                    (kept, _) => kept,
                };
                replaced |= matches!(compared, Change::Create(_) | Change::Recreate { .. });
                Ok(compared)
            })
            .collect()
    }

    fn set(&self, specs: &NEVec<&ContainerSpec>) -> Result<Change, DockerError> {
        let name = &specs.first().name;
        let members = NEVec::try_from_vec(self.actions(specs, true)?).ok_or_else(|| DockerError::missing(name))?;
        Ok(Change::Replace(ServiceSet::new(self.project, name, members, &self.networks, &self.observed.volumes)))
    }

    fn is_separate(&self, held: &ContainerInspectResponse) -> bool {
        self.observed.retain_others
            || held.id.as_ref().is_some_and(|id| self.observed.retained_containers.contains(id))
            || [Label::Session, Label::Manager].into_iter().any(|label| self.project.label(labels(held), label).is_some())
    }

    fn orphans(&self) -> Result<Vec<Change>, DockerError> {
        let settling = self.names.iter().flat_map(|name| self.transactions.addresses(name)).collect::<BTreeSet<_>>();
        self.ours
            .iter()
            .filter(|&(name, held)| !self.names.contains(name) && !settling.contains(name) && !self.is_separate(held))
            .map(|(&name, held)| Ok(Change::Remove { name: name.to_owned(), id: id_of(held)?.to_owned() }))
            .collect()
    }

    fn departing(&self, changes: &[Change], orphans: &[Change]) -> BTreeMap<&'plan str, String> {
        let id_at = |address: &str| self.ours.get(address).and_then(|held| held.id.as_deref());
        let retired = orphans.iter().filter_map(|change| match change {
            Change::Remove { name, .. } => Some((id_at(name)?, name.clone())),
            _ => None,
        });
        let replaced = changes.iter().flat_map(|change| {
            change.members().iter().filter_map(move |member| match (member, change.resource()) {
                (Change::Recreate { id, .. }, Resource::Container(name)) => Some((self.observed.containers.iter().find_map(|held| held.id.as_deref().filter(|held| held == id))?, name)),
                _ => None,
            })
        });
        let settled = self.names.iter().flat_map(|name| self.transactions.replaced(name).map(move |address| (address, *name))).filter_map(|(address, name)| Some((id_at(address)?, name.to_owned())));
        retired.chain(replaced).chain(settled).collect()
    }

    // --- [NETWORKS]

    fn missing_networks(&self) -> impl Iterator<Item = Change> {
        self.requests.iter().filter(|(name, _)| !self.networks.contains_key(name.as_str())).map(|(_, request)| Change::CreateNetwork(Box::new(request.clone())))
    }

    fn missing_volumes(&self) -> impl Iterator<Item = Change> {
        let missing = self.volumes().filter(|(volume, _)| !self.observed.volumes.iter().any(|held| held.name == *volume)).unique_by(|(volume, _)| *volume);
        missing.map(|(volume, spec)| {
            let mut labels = self.project.labels();
            labels.insert(self.project.namespace.key(Label::Name), spec.identity.clone());
            Change::CreateVolume { name: volume.to_owned(), body: Box::new(VolumeCreateRequest { labels: Some(labels), ..VolumeCreateRequest::default() }) }
        })
    }

    fn unused_networks(&self) -> Result<Vec<Change>, DockerError> {
        let separate = self.observed.containers.iter().filter(|held| !self.is_foreign_network(labels(held)) && self.is_separate(held)).collect::<Vec<_>>();
        let attached = separate.iter().flat_map(|held| held.network_settings.iter().flat_map(|settings| settings.networks.iter().flat_map(HashMap::keys))).collect::<BTreeSet<_>>();
        let used = |network: &Network| {
            let members = network.id.as_ref().and_then(|id| self.observed.network_members.get(id));
            self.foreign_members(network).next().is_some() || members.into_iter().flatten().any(|id| separate.iter().any(|held| held.id.as_ref() == Some(id)))
        };
        self.networks
            .iter()
            .filter(|&(name, network)| !self.observed.retain_others && !self.requests.contains_key(*name) && !attached.iter().any(|held| held == name) && !used(network))
            .map(|(&name, held)| held.id.clone().map(|id| Change::RemoveNetwork { name: name.to_owned(), id }).ok_or_else(|| DockerError::missing(name)))
            .collect()
    }

    fn port_holders(&self, changes: &[Change], departing: &BTreeMap<&str, String>) -> BTreeMap<String, BTreeSet<String>> {
        let bound = |held: &'plan ContainerInspectResponse| -> [Option<&'plan PortMap>; 2] {
            [held.network_settings.as_ref().and_then(|settings| settings.ports.as_ref()), held.host_config.as_ref().and_then(|config| config.port_bindings.as_ref())]
        };
        let holders = self
            .ours
            .values()
            .filter(|held| held.state.as_ref().is_none_or(|state| state.running != Some(false) || state.restarting == Some(true)))
            .filter_map(|held| Some((bound(held), departing.get(held.id.as_deref()?)?)))
            .collect::<Vec<_>>();
        changes
            .iter()
            .filter_map(|change| {
                let Resource::Container(name) = change.resource() else { return None };
                let wanted = change.members().iter().filter_map(|member| match member {
                    Change::Create(spec) | Change::Recreate { spec, .. } | Change::Start { spec, .. } if spec.started => spec.body.host_config.as_ref()?.port_bindings.as_ref(),
                    _ => None,
                });
                let before = holders
                    .iter()
                    .filter(|(held, holder)| **holder != name && wanted.clone().any(|wanted| held.iter().any(|held| ports::conflict(Some(wanted), *held))))
                    .map(|(_, holder)| (*holder).clone())
                    .collect::<BTreeSet<_>>();
                (!before.is_empty()).then_some((name, before))
            })
            .collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn plan_container(&self, spec: &ContainerSpec, held: &ContainerInspectResponse) -> Result<Change, DockerError> {
        spec.project.matches(labels(held)).ok_or_else(|| Conflict { name: spec.name.clone(), owner: ConflictOwner::Container(held.id.clone()) })?;
        let image = async {
            let id = held.image.as_deref().ok_or_else(|| DockerError::missing(format!("image of container {}", spec.name)))?;
            found(self.api().inspect_image(id, Some(InspectImageOptions { manifests: true, ..InspectImageOptions::default() })).await)
        };
        let networks = future::join_all(spec.networks().map(async |(name, _)| match found(self.api().inspect_network(name, None).await)? {
            Some(network) if spec.project.shares(network.labels.as_ref()) => Ok(Some((name.as_str(), network.id.ok_or_else(|| DockerError::missing(name))?))),
            Some(network) => Err(DockerError::from(Conflict { name: name.clone(), owner: ConflictOwner::Network(network.id) })),
            None => Ok(None),
        }));
        let (image, networks) = future::join(image, networks).await;
        let networks = networks.into_iter().flatten_ok().collect::<Result<BTreeMap<_, _>, _>>()?;
        let connected = networks::connected(spec, held, |name| networks.get(name).map(String::as_str));
        change(spec, held, image?.as_ref(), (!connected).then_some(Difference::NETWORKS), false)
    }
}

fn change(spec: &ContainerSpec, held: &ContainerInspectResponse, image: Option<&ImageInspect>, additional: impl IntoIterator<Item = Difference>, restoring: bool) -> Result<Change, DockerError> {
    let unset = HostConfig::default();
    let update = live_update(spec.body.host_config.as_ref().unwrap_or(&unset), held.host_config.as_ref().unwrap_or(&unset));
    let fixed = update.is_none().then_some(Difference::Field("HostConfig".into()));
    let update = update.filter(|body| body != &ContainerUpdateBody::default()).map(Box::new);
    let reasons = spec.differences(held, image)?.into_iter().chain(additional).chain(fixed).unique().collect();
    let status = held.state.as_ref().and_then(|state| state.status);
    let stopped = matches!(status, Some(ContainerStateStatusEnum::CREATED | ContainerStateStatusEnum::STOPPED | ContainerStateStatusEnum::EXITED));
    let running = matches!(status, Some(ContainerStateStatusEnum::RUNNING | ContainerStateStatusEnum::RESTARTING | ContainerStateStatusEnum::PAUSED));
    let healthcheck = spec
        .body
        .healthcheck
        .as_ref()
        .and_then(|health| health.test.as_deref())
        .filter(|test| !test.is_empty())
        .or_else(|| image.and_then(|image| image.config.as_ref()?.healthcheck.as_ref()?.test.as_deref()))
        .or_else(|| held.config.as_ref()?.healthcheck.as_ref()?.test.as_deref());
    let probed = spec.probe.check.is_some() || healthcheck.and_then(<[String]>::first).is_some_and(|word| word != "NONE");
    let (id, name, boxed) = (id_of(held)?.to_owned(), || spec.name.clone(), || Box::new(spec.clone()));
    Ok(match (NEVec::try_from_vec(reasons), update) {
        (Some(reasons), _) => Change::Recreate { id, spec: boxed(), reasons },
        (None, update) if !restoring && spec.started && stopped => Change::Start { id, spec: boxed(), update },
        (None, Some(body)) => Change::Update { name: name(), id, body },
        (None, None) if spec.started && (restoring || running) && probed => Change::Probe { id, spec: boxed() },
        (None, None) => Change::Unchanged { name: name() },
    })
}

fn levels(changes: Vec<Change>, dependencies: &Dependencies) -> Result<Vec<Vec<Change>>, DockerError> {
    let mut pending = changes.into_iter().map(|change| (change.resource(), change)).collect::<BTreeMap<_, _>>();
    let mut levels = Vec::new();
    while !pending.is_empty() {
        let waits = |resource: &Resource| match resource {
            Resource::Container(name) =>
                iter::chain(dependencies.previous.get(name), dependencies.ports.get(name).into_iter().flatten()).any(|before| pending.contains_key(&Resource::Container(before.clone()))),
            Resource::Network(_) | Resource::Volume(_) => false,
        };
        let blocked = pending.keys().filter(|resource| waits(resource)).cloned().collect::<BTreeSet<_>>();
        let (waiting, level): (BTreeMap<_, _>, BTreeMap<_, _>) = pending.into_iter().partition(|(resource, _)| blocked.contains(resource));
        if level.is_empty() {
            return Err(DockerError::DependencyCycle { resources: waiting.into_keys().collect() });
        }
        levels.push(level.into_values().collect());
        pending = waiting;
    }
    Ok(levels)
}
