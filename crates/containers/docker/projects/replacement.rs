use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use bollard::container::StartContainerResult;
use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerSummary, ContainerUpdateBody, EndpointSettings, HostConfig, Mount, MountPoint, MountType, MountVolumeOptions, Network, RestartPolicy,
    RestartPolicyNameEnum, Volume,
};
use bollard::query_parameters::InspectImageOptions;
use futures::future;
use hmac_sha256::Hash;
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use uuid::Uuid;

use crate::client::Docker;
use crate::containers::{ContainerSpec, auto_removes, id_of, is_active, is_running, labels, name_of, ports, summary_id, volume_mounts};
use crate::errors::{Conflict, ConflictOwner, DockerError, all};
use crate::projects::plan::Change;
use crate::projects::{Label, Observation, Project};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retention {
    Remove,
    Keep,
    KeepRunning,
}

#[derive(Debug, Clone)]
pub struct Member<'spec> {
    pub spec: &'spec ContainerSpec,
    pub predecessor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replaced {
    pub containers: Vec<String>,
    pub predecessors: Vec<String>,
}

#[derive(Debug)]
pub struct Failure<E> {
    pub cause: E,
    pub recovery: Result<(), NEVec<DockerError>>,
}

impl<E> From<Failure<E>> for NEVec<E>
where E: From<DockerError>
{
    fn from(Failure { cause, recovery }: Failure<E>) -> Self { Self::from((cause, recovery.err().into_iter().flatten().map(E::from).collect())) }
}

#[derive(Debug, PartialEq)]
pub struct ServiceSet {
    project: Project,
    name: String,
    members: NEVec<Change>,
    networks: BTreeMap<String, Option<String>>,
    volumes: BTreeMap<String, Volume>,
}

impl ServiceSet {
    pub(crate) fn new(project: &Project, name: &str, members: NEVec<Change>, networks: &BTreeMap<&str, &Network>, volumes: &[Volume]) -> Self {
        let installed = members.iter().filter_map(Change::installs);
        let joined = installed.clone().flat_map(ContainerSpec::networks).map(|(network, _)| (network.clone(), networks.get(network.as_str()).and_then(|held| held.id.clone()))).collect();
        let mounted = installed.flat_map(|spec| volume_mounts(&spec.body)).filter_map(|mount| mount.source.as_deref()).collect::<BTreeSet<_>>();
        let volumes = volumes.iter().filter(|volume| mounted.contains(volume.name.as_str())).map(|volume| (volume.name.clone(), volume.clone())).collect();
        Self { project: project.clone(), name: name.to_owned(), members, networks: joined, volumes }
    }

    #[must_use]
    pub fn name(&self) -> &str { &self.name }

    #[must_use]
    pub fn members(&self) -> &[Change] { self.members.as_ref() }

    pub(crate) async fn apply(self, docker: &Docker) -> Result<(), NEVec<DockerError>> {
        let Self { project, name, members, networks, volumes } = self;
        docker.recover_replacement(&project, &name).await?;
        let (installs, others): (Vec<_>, Vec<_>) = members.into_iter().partition(|change| change.installs().is_some());
        for change in others {
            Box::pin(docker.apply_change(&project, change, Retention::Remove)).await?;
        }
        let networks = docker.confirm_networks(&project, &networks).await?;
        docker.confirm_volumes(&volumes).await?;
        let installs = installs.iter().filter_map(|change| match change {
            Change::Create(spec) => Some(Member { spec, predecessor: None }),
            Change::Recreate { id, spec, .. } => Some(Member { spec, predecessor: Some(id.clone()) }),
            _ => None,
        });
        let Some(installs) = NEVec::try_from_vec(installs.collect()) else { return Ok(()) };
        let replacement = Replacement { docker, project: &project, name: &name, retention: Retention::Remove, networks: &networks };
        replacement.run(installs, async |_, _| Ok(()), async |spec, id| docker.wait_ready(spec, id).await).await.map(drop).map_err(flattened)
    }
}

fn flattened(Failure { mut cause, recovery }: Failure<NEVec<DockerError>>) -> NEVec<DockerError> {
    cause.extend(recovery.err().into_iter().flatten());
    cause
}

// --- [RECORDS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
enum Phase {
    Active,
    Incoming,
    Running,
    Stopped,
    Committed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Mark {
    position: usize,
    total: usize,
    started: bool,
    kept: bool,
}

#[derive(Debug, Clone, Copy)]
struct Record<'held> {
    address: &'held str,
    name: &'held str,
    phase: Phase,
    position: usize,
    mark: Option<Mark>,
}

impl Record<'_> {
    const fn is_candidate(&self) -> bool { matches!(self.phase, Phase::Active | Phase::Incoming) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settlement {
    Kept,
    Commit,
    Finish,
    Restore,
}

pub(crate) struct Transaction<'held> {
    token: &'held str,
    settlement: Settlement,
    records: Vec<Record<'held>>,
}

impl<'held> Transaction<'held> {
    fn new(records: Vec<(&'held str, Record<'held>)>) -> Option<Self> {
        let token = records.iter().filter(|(_, record)| record.phase != Phase::Active).map(|(token, _)| *token).all_equal_value().ok()?;
        let records = records.into_iter().filter(|(held, _)| *held == token).map(|(_, record)| record).sorted_by_key(|record| record.position).collect::<Vec<_>>();
        let of = |phase| records.iter().filter(move |record| record.phase == phase);
        let predecessors = of(Phase::Running).chain(of(Phase::Stopped)).count();
        let candidates = records.iter().filter(|record| record.is_candidate());
        let whole = |held: usize| candidates.clone().all(|record| record.mark.is_some_and(|mark| mark.total == held)) && candidates.clone().map(|record| (record.position, record.name)).all_unique();
        let active = of(Phase::Active).count();
        let settlement = match (of(Phase::Committed).count(), of(Phase::Incoming).count()) {
            (1, 0) if active > 0 && whole(active) => Settlement::Commit,
            (0, 0) if predecessors > 0 && active > 0 && whole(active) && of(Phase::Active).all(|record| record.mark.is_some_and(|mark| mark.kept)) => Settlement::Kept,
            (0, incoming) if predecessors == 0 && active > 0 && whole(active + incoming) => Settlement::Finish,
            (0, _) => Settlement::Restore,
            _ => return None,
        };
        Some(Self { token, settlement, records })
    }

    pub(crate) fn holder(&self, name: &str) -> Option<(&'held str, bool)> {
        let candidate = self.records.iter().find(|record| record.is_candidate() && record.name == name);
        match self.settlement {
            Settlement::Kept | Settlement::Commit | Settlement::Finish => candidate.map(|record| (record.address, false)),
            Settlement::Restore => self.records.iter().find(|record| !record.is_candidate() && record.name == name).map(|record| (record.address, record.phase == Phase::Running)),
        }
    }

    fn replaced(&self) -> impl Iterator<Item = &'held str> {
        let restores = self.settlement == Settlement::Restore;
        self.records.iter().filter(move |record| self.settlement != Settlement::Kept && (record.phase != Phase::Active || restores)).map(|record| record.address)
    }
}

#[derive(Default)]
pub(crate) struct Transactions<'held>(BTreeMap<&'held str, Option<Transaction<'held>>>);

impl<'held> Transactions<'held> {
    pub(crate) fn read(project: &Project, containers: impl IntoIterator<Item = (&'held str, Option<&'held HashMap<String, String>>)>) -> Self {
        let prefix = prefix(project);
        let records = containers.into_iter().filter_map(|(address, labels)| {
            let marked = project.label(labels, Label::Replacement).and_then(|mark| {
                let [key, token, position, total, started, kept] = mark.split('.').collect_array()?;
                Some((key, token, Mark { position: position.parse().ok()?, total: total.parse().ok()?, started: started.parse().ok()?, kept: kept.parse().ok()? }))
            });
            let mark = marked.map(|(.., mark)| mark);
            match address.strip_prefix(&prefix) {
                Some(staged) => {
                    let [key, token, phase, position, name] = staged.splitn(5, '.').collect_array()?;
                    Some((key, (token, Record { address, name, phase: phase.parse().ok()?, position: position.parse().ok()?, mark })))
                }
                None => marked.map(|(key, token, active)| (key, (token, Record { address, name: address, phase: Phase::Active, position: active.position, mark }))),
            }
        });
        let staged = records.into_group_map().into_iter().filter(|(_, records)| records.iter().any(|(_, record)| record.phase != Phase::Active));
        Self(staged.map(|(key, held)| (key, Transaction::new(held))).collect())
    }

    pub(crate) fn interrupted(&self, name: &str) -> Result<Option<&Transaction<'held>>, DockerError> {
        match self.0.get(key(name).as_str()) {
            None => Ok(None),
            Some(None) => Err(Conflict { name: name.to_owned(), owner: ConflictOwner::Replacement }.into()),
            Some(Some(transaction)) => Ok(Some(transaction).filter(|transaction| transaction.settlement != Settlement::Kept)),
        }
    }

    pub(crate) fn addresses(&self, name: &str) -> impl Iterator<Item = &'held str> {
        self.0.get(key(name).as_str()).into_iter().flatten().flat_map(|transaction| transaction.records.iter()).filter(|record| record.phase != Phase::Active).map(|record| record.address)
    }

    pub(crate) fn replaced(&self, name: &str) -> impl Iterator<Item = &'held str> { self.0.get(key(name).as_str()).into_iter().flatten().flat_map(Transaction::replaced) }
}

fn prefix(project: &Project) -> String { format!("{}.replacement.", project.namespace) }

pub(crate) fn key(name: &str) -> String { hex::encode(Hash::hash(name.as_bytes())) }

fn retained_prefix(project: &Project) -> String { format!("{}.retained.", project.namespace) }

impl Project {
    #[must_use]
    pub fn runs_currently(&self, held: &ContainerSummary) -> bool {
        let staged = [prefix(self), retained_prefix(self)];
        self.owns(held.labels.as_ref()) && held.names.iter().flatten().map(|name| name.trim_start_matches('/')).any(|name| !staged.iter().any(|prefix| name.starts_with(prefix)))
    }

    #[must_use]
    pub fn retains(&self, held: &ContainerSummary) -> bool {
        let prefix = retained_prefix(self);
        self.owns(held.labels.as_ref()) && held.names.iter().flatten().any(|name| name.trim_start_matches('/').starts_with(&prefix))
    }
}

impl Observation {
    #[must_use]
    pub fn replacing(&self, project: &Project) -> BTreeSet<&str> {
        let prefix = prefix(project);
        let staged = |name: &str| Some(name.strip_prefix(&prefix)?.split_once('.')?.0.to_owned());
        let marked = |held| Some(project.label(labels(held), Label::Replacement)?.split_once('.')?.0.to_owned());
        let named = self.containers.iter().filter_map(|held| Some((name_of(held)?, held))).collect::<Vec<_>>();
        let keys = named.iter().filter_map(|(name, _)| staged(name)).collect::<BTreeSet<_>>();
        named.into_iter().filter(|(name, held)| staged(name).or_else(|| marked(held)).is_some_and(|key| keys.contains(&key))).map(|(name, _)| name).collect()
    }
}

// --- [OCCUPANCY]

struct Occupancy<'held> {
    host: Option<&'held HostConfig>,
    networks: Option<&'held HashMap<String, EndpointSettings>>,
    storage: Option<Vec<(Option<MountType>, Option<&'held str>, bool)>>,
}

impl<'held> From<&'held ContainerCreateBody> for Occupancy<'held> {
    fn from(body: &'held ContainerCreateBody) -> Self {
        let mounts = body.host_config.iter().flat_map(|host| host.mounts.iter().flatten());
        Self {
            host: body.host_config.as_ref(),
            networks: body.networking_config.as_ref().and_then(|config| config.endpoints_config.as_ref()),
            storage: Some(mounts.map(|mount| (mount.typ, mount.source.as_deref(), mount.read_only == Some(true))).collect()),
        }
    }
}

impl<'held> From<&'held ContainerInspectResponse> for Occupancy<'held> {
    fn from(held: &'held ContainerInspectResponse) -> Self {
        let mount = |mount: &'held MountPoint| {
            let typ = mount.typ.as_deref().and_then(|typ| typ.parse::<MountType>().ok());
            (typ, if typ == Some(MountType::VOLUME) { mount.name.as_deref() } else { mount.source.as_deref() }, mount.rw == Some(false))
        };
        Self {
            host: held.host_config.as_ref(),
            networks: held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref()),
            storage: held.mounts.as_ref().map(|mounts| mounts.iter().map(mount).collect()),
        }
    }
}

impl Occupancy<'_> {
    fn can_run_beside(&self, held: &ContainerInspectResponse) -> bool {
        let hosts = [held.host_config.as_ref(), self.host].into_iter().flatten().collect::<Vec<_>>();
        let shares_namespace = |host: &&HostConfig| host.network_mode.as_deref().is_some_and(|mode| mode == "host" || mode.starts_with("container:"));
        let inherits_mounts = |host: &&HostConfig| host.volumes_from.as_ref().is_some_and(|from| !from.is_empty()) || host.binds.as_ref().is_some_and(|binds| !binds.is_empty());
        let published = self.host.and_then(|host| host.port_bindings.as_ref());
        let live = held.network_settings.as_ref().and_then(|settings| settings.ports.as_ref());
        let declared = held.host_config.as_ref().and_then(|host| host.port_bindings.as_ref());
        let attached = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref());
        let same_address = self.networks.into_iter().flatten().any(|(network, next)| attached.and_then(|networks| networks.get(network)).is_some_and(|endpoint| reserves_same_address(next, endpoint)));
        let same_storage = held
            .mounts
            .as_deref()
            .zip(self.storage.as_ref())
            .is_none_or(|(held, next)| next.iter().any(|&(typ, source, read_only)| held.iter().any(|held| !(read_only && held.rw == Some(false)) && is_same_storage(typ, source, held))));
        is_running(held)
            && !hosts.iter().any(|host| host.auto_remove == Some(true) || shares_namespace(host) || inherits_mounts(host))
            && !matches!(hosts.as_slice(), [current, next] if shares_device(current, next))
            && !same_address
            && !same_storage
            && !ports::conflict(published, live)
            && !ports::conflict(published, declared)
    }
}

fn reserves_same_address(next: &EndpointSettings, held: &EndpointSettings) -> bool {
    let requested = next.ipam_config.as_ref();
    let same = |wanted: Option<&str>, live: Option<&str>| {
        wanted.filter(|wanted| !wanted.is_empty()).zip(live).is_some_and(|(wanted, live)| match (wanted.parse::<IpAddr>(), live.parse::<IpAddr>()) {
            (Ok(wanted), Ok(live)) => wanted == live,
            _ => wanted.eq_ignore_ascii_case(live),
        })
    };
    same(requested.and_then(|config| config.ipv4_address.as_deref()), held.ip_address.as_deref())
        || same(requested.and_then(|config| config.ipv6_address.as_deref()), held.global_ipv6_address.as_deref())
        || same(next.mac_address.as_deref(), held.mac_address.as_deref())
}

fn shares_device(held: &HostConfig, next: &HostConfig) -> bool {
    let requests = |host: &HostConfig| host.device_requests.as_ref().is_some_and(|devices| !devices.is_empty());
    let mapped = |host: &HostConfig| host.devices.as_ref().is_some_and(|devices| !devices.is_empty());
    let uuids = |ids: &[String]| {
        let uuid = |device: &str| Uuid::parse_str(device.strip_prefix("nvidia.com/gpu=").unwrap_or(device).strip_prefix("GPU-")?).ok();
        ids.iter().map(|device| uuid(device)).collect::<Option<BTreeSet<_>>>()
    };
    mapped(held) && (mapped(next) || requests(next))
        || mapped(next) && requests(held)
        || held.device_requests.iter().flatten().cartesian_product(next.device_requests.iter().flatten()).any(|(held, next)| match (held.device_ids.as_deref(), next.device_ids.as_deref()) {
            (Some(held @ [_, ..]), Some(next @ [_, ..])) => uuids(held).zip(uuids(next)).is_none_or(|(held, next)| !held.is_disjoint(&next)),
            _ => true,
        })
}

fn is_same_storage(typ: Option<MountType>, source: Option<&str>, held: &MountPoint) -> bool {
    source.is_some_and(|source| match typ {
        Some(MountType::VOLUME) => held.name.as_deref() == Some(source),
        Some(MountType::BIND) => held.source.as_ref().is_some_and(|held| Path::new(source).starts_with(held) || Path::new(held).starts_with(source)),
        _ => false,
    })
}

// --- [REPLACEMENT]

struct Replacement<'run> {
    docker: &'run Docker,
    project: &'run Project,
    name: &'run str,
    retention: Retention,
    networks: &'run BTreeMap<String, String>,
}

struct Prepared<'spec> {
    position: usize,
    spec: &'spec ContainerSpec,
    id: String,
    predecessor: Option<ContainerInspectResponse>,
    ready: bool,
    restart_policy: Option<RestartPolicy>,
}

impl Replacement<'_> {
    fn address(&self, token: &str, phase: Phase, position: usize, name: &str) -> String { format!("{}{}.{token}.{phase}.{position}.{name}", prefix(self.project), key(self.name)) }

    async fn run<E>(
        &self,
        members: NEVec<Member<'_>>,
        prepare: impl AsyncFn(&ContainerSpec, &str) -> Result<(), E>,
        mut ready: impl AsyncFnMut(&ContainerSpec, &str) -> Result<(), E>,
    ) -> Result<Replaced, Failure<E>>
    where
        E: From<NEVec<DockerError>>,
    {
        let refused = |failure: DockerError| Failure { cause: E::from(NEVec::new(failure)), recovery: Ok(()) };
        let mut resolved = Vec::new();
        for member in members {
            resolved.push((member.spec, self.predecessor(&member).await.map_err(refused)?));
        }
        let token = match resolved.iter().find_map(|(_, held)| held.as_ref()) {
            Some(held) => id_of(held).map_err(refused)?.to_owned(),
            None => Uuid::new_v4().simple().to_string(),
        };
        let replaced = Box::pin(self.switch(&token, resolved, &prepare, &mut ready)).await;
        match replaced {
            Err(cause) => Err(Failure { cause, recovery: Box::pin(self.docker.recover_replacement(self.project, self.name)).await }),
            Ok((containers, staged)) if self.retention == Retention::Remove => match self.commit(&token, staged).await {
                Ok(()) => Ok(Replaced { containers, predecessors: Vec::new() }),
                Err(failures) => Err(Failure { cause: E::from(failures), recovery: Ok(()) }),
            },
            Ok((containers, staged)) => Ok(Replaced { containers, predecessors: staged.into_iter().map(|(_, _, id)| id).collect() }),
        }
    }

    async fn predecessor(&self, Member { spec, predecessor }: &Member<'_>) -> Result<Option<ContainerInspectResponse>, DockerError> {
        let taken = |id: Option<String>| DockerError::from(Conflict { name: spec.name.clone(), owner: ConflictOwner::Container(id) });
        let current = self.docker.container(&spec.name).await?;
        let previous = match predecessor {
            Some(id) => Some(self.docker.container(id).await?.ok_or_else(|| DockerError::missing(&spec.name))?),
            None => None,
        };
        if let Some(current) = current
            && previous.as_ref().is_none_or(|previous| previous.id != current.id)
        {
            return Err(taken(current.id));
        }
        if let Some(previous) = &previous {
            self.project.shares(labels(previous)).ok_or_else(|| taken(previous.id.clone()))?;
            (self.retention == Retention::Remove || !auto_removes(previous.host_config.as_ref())).ok_or_else(|| DockerError::Unretainable { name: spec.name.clone() })?;
        }
        Ok(previous)
    }

    async fn switch<E: From<NEVec<DockerError>>>(
        &self,
        token: &str,
        members: Vec<(&ContainerSpec, Option<ContainerInspectResponse>)>,
        prepare: &impl AsyncFn(&ContainerSpec, &str) -> Result<(), E>,
        ready: &mut impl AsyncFnMut(&ContainerSpec, &str) -> Result<(), E>,
    ) -> Result<(Vec<String>, Vec<(usize, String, String)>), E> {
        let docker = self.docker;
        let failed = |failure: DockerError| E::from(NEVec::new(failure));
        let total = members.len();
        let running = members.iter().filter_map(|(_, held)| held.clone()).collect::<Vec<_>>();
        let mut prepared = Vec::<Prepared<'_>>::new();
        let mut beside = false;
        for (position, (spec, predecessor)) in members.into_iter().enumerate() {
            let same_name = predecessor.as_ref().filter(|held| name_of(held) == Some(&spec.name));
            let (mut body, inherited) = docker.inherit_storage(spec, same_name.and_then(|held| held.mounts.as_deref()).unwrap_or_default()).await.map_err(failed)?;
            let mark = format!("{}.{token}.{position}.{total}.{}.{}", key(self.name), spec.started, self.retention != Retention::Remove);
            let mut labels = spec.labels().map_err(failed)?;
            labels.insert(self.project.namespace.key(Label::Replacement), mark);
            body.labels = Some(labels);
            beside = position == 0 && predecessor.is_some() && running.iter().all(|held| Occupancy::from(&body).can_run_beside(held));
            let early = beside && spec.started;
            if self.retention == Retention::KeepRunning && !early && predecessor.as_ref().is_some_and(is_active) {
                return Err(failed(DockerError::Unretainable { name: spec.name.clone() }));
            }
            for (name, endpoint) in body.networking_config.iter_mut().flat_map(|config| config.endpoints_config.iter_mut().flat_map(HashMap::iter_mut)) {
                endpoint.network_id = self.networks.get(name).cloned().or(endpoint.network_id.take());
            }
            let detached = early.then(|| detach_aliases(&mut body));
            let address = self.address(token, Phase::Incoming, position, &spec.name);
            let id = docker
                .create_named(spec, &address, body, |mount| inherited.iter().any(|(source, target)| mount.source.as_ref() == Some(source) && mount.target.as_ref() == Some(target)))
                .await
                .map_err(failed)?;
            prepare(spec, &id).await?;
            docker.upload(&id, &spec.uploads).await.map_err(failed)?;
            let restart_policy = match detached {
                Some((aliases, policy)) => {
                    docker.api().start_container(&id, None).await.map_err(|source| failed(source.into()))?;
                    ready(spec, &id).await?;
                    if !aliases.is_empty() {
                        docker.attach_aliases(&id, &aliases).await.map_err(failed)?;
                        ready(spec, &id).await?;
                    }
                    policy
                }
                None => None,
            };
            prepared.push(Prepared { position, spec, id, predecessor, ready: early, restart_policy });
        }
        let overlaps = beside && total == 1;
        let mut staged = Vec::new();
        for Prepared { position, predecessor, .. } in prepared.iter().rev() {
            let Some(held) = predecessor else { continue };
            let id = id_of(held).map_err(failed)?;
            if auto_removes(held.host_config.as_ref()) {
                docker.stop_and_remove(id).await.map_err(failed)?;
                continue;
            }
            let name = name_of(held).unwrap_or_default();
            let phase = if is_active(held) { Phase::Running } else { Phase::Stopped };
            docker.rename(id, &self.address(token, phase, *position, name)).await.map_err(failed)?;
            if !overlaps {
                docker.stop(id).await.map_err(failed)?;
            }
            staged.push((*position, name.to_owned(), id.to_owned()));
        }
        for Prepared { spec, id, ready: started, restart_policy, .. } in &prepared {
            match (spec.started, started) {
                (false, _) => (),
                (true, false) => {
                    docker.api().start_container(id, None).await.map_err(|source| failed(source.into()))?;
                    ready(spec, id).await?;
                }
                (true, true) => {
                    if !overlaps {
                        ready(spec, id).await?;
                    }
                    if restart_policy.is_some() {
                        let body = ContainerUpdateBody { restart_policy: restart_policy.clone(), ..ContainerUpdateBody::default() };
                        docker.api().update_container(id, body).await.map_err(|source| failed(source.into()))?;
                    }
                }
            }
        }
        for Prepared { spec, id, .. } in &prepared {
            docker.rename(id, &spec.name).await.map_err(failed)?;
        }
        staged.reverse();
        Ok((prepared.into_iter().map(|Prepared { id, .. }| id).collect(), staged))
    }

    async fn commit(&self, token: &str, staged: Vec<(usize, String, String)>) -> Result<(), NEVec<DockerError>> {
        let (marker, others): (Vec<_>, Vec<_>) = staged.into_iter().partition(|(_, _, id)| id == token);
        for (position, name, id) in marker {
            self.docker.rename(&id, &self.address(token, Phase::Committed, position, &name)).await?;
        }
        self.docker.remove_predecessors(token, others.iter().map(|(_, _, id)| id.as_str())).await
    }
}

fn detach_aliases(body: &mut ContainerCreateBody) -> (BTreeMap<String, EndpointSettings>, Option<RestartPolicy>) {
    let endpoints = body.networking_config.iter_mut().filter_map(|config| config.endpoints_config.as_mut()).flat_map(HashMap::iter_mut);
    let aliases = endpoints
        .filter_map(|(name, endpoint)| {
            let aliases = endpoint.aliases.take().filter(|aliases| !aliases.is_empty())?;
            Some((name.clone(), EndpointSettings { aliases: Some(aliases), ..endpoint.clone() }))
        })
        .collect();
    let policy = body.host_config.as_mut().and_then(|host| host.restart_policy.replace(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() }));
    (aliases, policy)
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REPLACING]

impl Docker {
    pub async fn replace<E: From<NEVec<DockerError>>>(
        &self,
        project: &Project,
        name: &str,
        members: NEVec<Member<'_>>,
        retention: Retention,
        prepare: impl AsyncFn(&ContainerSpec, &str) -> Result<(), E>,
        ready: impl AsyncFnMut(&ContainerSpec, &str) -> Result<(), E>,
    ) -> Result<Replaced, Failure<E>> {
        Replacement { docker: self, project, name, retention, networks: &BTreeMap::new() }.run(members, prepare, ready).await
    }

    pub(crate) async fn recreate(&self, spec: &ContainerSpec, id: &str, retention: Retention) -> Result<(), NEVec<DockerError>> {
        self.recover_replacement(&spec.project, &spec.name).await?;
        match self.container(&spec.name).await? {
            Some(held) if held.id.as_deref() != Some(id) && spec.project.matches(labels(&held)) && spec.differences(&held)?.is_empty() => return self.start(spec, id_of(&held)?).await,
            None if auto_removes(spec.body.host_config.as_ref()) && self.container(id).await?.is_none() => return self.install(spec).await,
            _ => (),
        }
        let members = nev![Member { spec, predecessor: Some(id.to_owned()) }];
        self.replace(&spec.project, &spec.name, members, retention, async |_, _| Ok(()), async |member, candidate| self.wait_ready(member, candidate).await).await.map(drop).map_err(flattened)
    }

    pub(crate) async fn install(&self, spec: &ContainerSpec) -> Result<(), NEVec<DockerError>> {
        let staged = (!spec.uploads.is_empty()).then(|| format!("{}{}.{}.{}.0.{}", prefix(&spec.project), key(&spec.name), Uuid::new_v4().simple(), Phase::Incoming, spec.name));
        let body = ContainerCreateBody { labels: Some(spec.labels()?), ..spec.configuration() };
        let id = self.create_named(spec, staged.as_deref().unwrap_or(&spec.name), body, |_| false).await?;
        if staged.is_some() {
            let prepared = async {
                self.upload(&id, &spec.uploads).await?;
                self.rename(&id, &spec.name).await
            }
            .await;
            if let Err(failure) = prepared {
                return Err(NEVec::from((failure, self.remove(&id).await.err().into_iter().collect())));
            }
        }
        self.start(spec, &id).await
    }

    pub async fn start(&self, spec: &ContainerSpec, id: &str) -> Result<(), NEVec<DockerError>> {
        if !spec.started {
            return Ok(());
        }
        let started = self.api().start_container(id, None).await.map_err(DockerError::from)?;
        match self.wait_ready(spec, id).await {
            Err(mut failures) if started == StartContainerResult::Started => {
                failures.extend(self.stop(id).await.err());
                Err(failures)
            }
            outcome => outcome,
        }
    }

    async fn inherit_storage(&self, spec: &ContainerSpec, previous: &[MountPoint]) -> Result<(ContainerCreateBody, Vec<(String, String)>), DockerError> {
        let mut body = spec.configuration();
        let volumes =
            previous.iter().filter(|mount| mount.typ.as_deref() == Some("volume")).filter_map(|mount| Some((mount.name.as_deref()?, mount.destination.as_deref()?, mount.rw))).collect::<Vec<_>>();
        if volumes.is_empty() {
            return Ok((body, Vec::new()));
        }
        let mounts = body.host_config.get_or_insert_default().mounts.get_or_insert_default();
        let populated = mounts.iter_mut().filter(|mount| mount.typ == Some(MountType::VOLUME) && volumes.iter().any(|(source, ..)| mount.source.as_deref() == Some(source)));
        populated.for_each(|mount| mount.volume_options.get_or_insert_default().no_copy = Some(true));
        let unstated = volumes.into_iter().filter(|(_, target, _)| !mounts.iter().any(|mount| mount.target.as_deref() == Some(target))).collect::<Vec<_>>();
        let declared = if unstated.is_empty() {
            BTreeSet::new()
        } else {
            let image = self.api().inspect_image(&spec.image.name, Some(InspectImageOptions { manifests: true, ..InspectImageOptions::default() })).await?;
            image.config.and_then(|config| config.volumes).into_iter().flatten().collect()
        };
        let inherited = unstated.into_iter().filter(|(_, target, _)| declared.contains(*target)).collect::<Vec<_>>();
        mounts.extend(inherited.iter().map(|&(source, target, writable)| Mount {
            typ: Some(MountType::VOLUME),
            source: Some(source.to_owned()),
            target: Some(target.to_owned()),
            read_only: writable.map(|writable| !writable),
            volume_options: Some(MountVolumeOptions { no_copy: Some(true), ..MountVolumeOptions::default() }),
            ..Mount::default()
        }));
        let shared = mounts.iter().filter(|mount| previous.iter().any(|held| is_same_storage(mount.typ, mount.source.as_deref(), held))).filter_map(|mount| mount.target.as_deref());
        let overwritten = shared.flat_map(|target| spec.uploads.iter().filter(move |upload| Path::new(&upload.path).starts_with(target))).next();
        overwritten.map_or(Ok(()), |upload| Err(DockerError::SharedUpload { name: spec.name.clone(), path: upload.path.clone() }))?;
        let inherited = inherited.into_iter().map(|(source, target, _)| (source.to_owned(), target.to_owned())).collect();
        Ok((body, inherited))
    }

    async fn confirm_networks(&self, project: &Project, expected: &BTreeMap<String, Option<String>>) -> Result<BTreeMap<String, String>, DockerError> {
        let mut networks = BTreeMap::new();
        for (name, planned) in expected {
            let held = self.api().inspect_network(name, None).await?;
            let id = held.id.ok_or_else(|| DockerError::missing(name))?;
            let unchanged = project.owns(held.labels.as_ref()) && planned.as_ref().is_none_or(|planned| planned == &id);
            unchanged.ok_or_else(|| Conflict { name: name.clone(), owner: ConflictOwner::Network(Some(id.clone())) })?;
            networks.insert(name.clone(), id);
        }
        Ok(networks)
    }

    async fn confirm_volumes(&self, expected: &BTreeMap<String, Volume>) -> Result<(), DockerError> {
        for (name, planned) in expected {
            let held = self.api().inspect_volume(name).await?;
            let identity = |volume: &Volume| (volume.driver.clone(), volume.created_at.clone(), volume.labels.clone(), volume.options.clone(), volume.mountpoint.clone());
            (identity(&held) == identity(planned)).ok_or_else(|| Conflict { name: name.clone(), owner: ConflictOwner::Volume })?;
        }
        Ok(())
    }
}

// --- [RECOVERY]

impl Docker {
    pub async fn recover_replacements(&self, project: &Project) -> Result<(), NEVec<DockerError>> { self.settle(project, None).await }

    pub async fn recover_replacement(&self, project: &Project, name: &str) -> Result<(), NEVec<DockerError>> { self.settle(project, Some(name)).await }

    pub async fn predecessors(&self, project: &Project, name: &str) -> Result<Vec<String>, DockerError> {
        self.with_transaction(project, name, async |transaction, ids| {
            Ok(transaction.into_iter().flat_map(|transaction| transaction.records.iter()).filter(|record| !record.is_candidate()).filter_map(|record| ids.get(record.address).cloned()).collect())
        })
        .await
    }

    pub async fn complete_handover(&self, project: &Project, name: &str) -> Result<(), NEVec<DockerError>> {
        self.with_transaction(project, name, async |transaction, ids| match transaction {
            None => Ok(()),
            Some(transaction) if matches!(transaction.settlement, Settlement::Kept | Settlement::Commit) => self.finish_commit(project, transaction, ids).await,
            Some(_) => Err(DockerError::from(Conflict { name: name.to_owned(), owner: ConflictOwner::Replacement }).into()),
        })
        .await
    }

    pub async fn roll_back_handover(&self, project: &Project, name: &str) -> Result<(), NEVec<DockerError>> {
        self.with_transaction(project, name, async |transaction, ids| match transaction {
            None => Ok(()),
            Some(transaction) => self.restore(project, key(name).as_str(), transaction, ids).await,
        })
        .await
    }

    async fn with_transaction<T, E: From<DockerError>>(&self, project: &Project, name: &str, act: impl AsyncFnOnce(Option<&Transaction<'_>>, &HashMap<&str, String>) -> Result<T, E>) -> Result<T, E> {
        let containers = self.scoped_containers(project).await?;
        let (transactions, ids) = indexed(project, &containers)?;
        match transactions.0.get(key(name).as_str()) {
            Some(None) => Err(DockerError::from(Conflict { name: name.to_owned(), owner: ConflictOwner::Replacement }).into()),
            transaction => act(transaction.and_then(Option::as_ref), &ids).await,
        }
    }

    async fn settle(&self, project: &Project, name: Option<&str>) -> Result<(), NEVec<DockerError>> {
        let containers = self.scoped_containers(project).await?;
        let (transactions, ids) = indexed(project, &containers)?;
        let selected = name.map(key);
        let mut failures = Vec::new();
        for (key, transaction) in transactions.0.iter().filter(|(key, _)| selected.as_deref().is_none_or(|selected| selected == **key)) {
            let settled = match transaction {
                None => Err(DockerError::from(Conflict { name: name.unwrap_or(key).to_owned(), owner: ConflictOwner::Replacement }).into()),
                Some(transaction) => match transaction.settlement {
                    Settlement::Kept => Ok(()),
                    Settlement::Commit => self.finish_commit(project, transaction, &ids).await,
                    Settlement::Finish => self.finish_install(transaction, &ids).await,
                    Settlement::Restore => self.restore(project, key, transaction, &ids).await,
                },
            };
            failures.extend(settled.err().into_iter().flatten());
        }
        all(failures)
    }

    async fn scoped_containers(&self, project: &Project) -> Result<Vec<ContainerSummary>, DockerError> {
        let mut containers = self.project_containers(project).await?;
        containers.retain(|held| project.matches(held.labels.as_ref()));
        Ok(containers)
    }

    async fn finish_install(&self, transaction: &Transaction<'_>, ids: &HashMap<&str, String>) -> Result<(), NEVec<DockerError>> {
        for record in transaction.records.iter().filter(|record| record.phase == Phase::Incoming) {
            self.rename(id_at(ids, record)?, record.name).await?;
        }
        Ok(())
    }

    async fn finish_commit(&self, project: &Project, transaction: &Transaction<'_>, ids: &HashMap<&str, String>) -> Result<(), NEVec<DockerError>> {
        if transaction.settlement == Settlement::Commit {
            let started = transaction.records.iter().filter(|record| record.phase == Phase::Active && record.mark.is_some_and(|mark| mark.started));
            let confirmed = future::join_all(started.map(async |record| Box::pin(self.confirm_ready(project, id_at(ids, record)?)).await)).await;
            all(confirmed.into_iter().filter_map(Result::err).flatten().collect())?;
        }
        let predecessors = transaction.records.iter().filter(|record| !record.is_candidate()).map(|record| id_at(ids, record)).collect::<Result<Vec<_>, _>>()?;
        self.remove_predecessors(transaction.token, predecessors.into_iter().filter(|id| *id != transaction.token)).await
    }

    async fn confirm_ready(&self, project: &Project, id: &str) -> Result<(), NEVec<DockerError>> {
        let held = self.container(id).await?.ok_or_else(|| DockerError::missing(id))?;
        self.wait_ready_as_recorded(project, &held).await
    }

    async fn restore(&self, project: &Project, key: &str, transaction: &Transaction<'_>, ids: &HashMap<&str, String>) -> Result<(), NEVec<DockerError>> {
        let (candidates, predecessors): (Vec<_>, Vec<_>) = transaction.records.iter().partition(|record| record.is_candidate());
        let mut previous = Vec::new();
        for record in &predecessors {
            previous.push(self.container(id_at(ids, record)?).await?.ok_or_else(|| DockerError::missing(record.name))?);
        }
        let overlaps = !previous.is_empty() && previous.iter().all(is_running);
        let remove = async || {
            for record in candidates.iter().rev() {
                self.stop_and_remove(id_at(ids, record)?).await?;
            }
            Ok::<_, DockerError>(())
        };
        if overlaps {
            for record in candidates.iter().filter(|record| record.phase == Phase::Active) {
                let address = format!("{}{key}.{}.{}.{}.{}", prefix(project), transaction.token, Phase::Incoming, record.position, record.name);
                self.rename(id_at(ids, record)?, &address).await?;
            }
        } else {
            remove().await?;
        }
        let mut failures = Vec::new();
        for (record, held) in predecessors.iter().zip(&previous) {
            let id = id_of(held)?;
            if record.phase != Phase::Stopped {
                self.api().start_container(id, None).await.map_err(DockerError::from)?;
            }
            self.rename(id, record.name).await?;
            if record.phase != Phase::Stopped {
                failures.extend(self.wait_ready_as_recorded(project, held).await.err().into_iter().flatten());
            }
        }
        if overlaps && failures.is_empty() {
            remove().await?;
        }
        all(failures)
    }

    async fn remove_predecessors<'id>(&self, token: &str, others: impl IntoIterator<Item = &'id str>) -> Result<(), NEVec<DockerError>> {
        let removed = future::join_all(others.into_iter().map(|id| self.stop_and_remove(id))).await;
        all(removed.into_iter().filter_map(Result::err).collect())?;
        Ok(self.stop_and_remove(token).await?)
    }
}

fn indexed<'held>(project: &Project, containers: &'held [ContainerSummary]) -> Result<(Transactions<'held>, HashMap<&'held str, String>), DockerError> {
    let named = containers.iter().flat_map(|held| held.names.iter().flatten().map(move |name| (name.trim_start_matches('/'), held)));
    let ids = named.clone().map(|(address, held)| summary_id(held).map(|id| (address, id.to_owned()))).collect::<Result<_, _>>()?;
    Ok((Transactions::read(project, named.map(|(address, held)| (address, held.labels.as_ref()))), ids))
}

fn id_at<'ids>(ids: &'ids HashMap<&str, String>, record: &Record<'_>) -> Result<&'ids str, DockerError> {
    ids.get(record.address).map(String::as_str).ok_or_else(|| DockerError::missing(record.address))
}

// --- [RETENTION]

impl Docker {
    pub async fn retain(&self, project: &Project, id: &str) -> Result<(), DockerError> {
        let held = self.container(id).await?.ok_or_else(|| DockerError::missing(id))?;
        let address = format!("{}{id}", retained_prefix(project));
        let owned = held.id.as_deref() == Some(id) && project.matches(labels(&held)) && !auto_removes(held.host_config.as_ref());
        owned.ok_or_else(|| Conflict { name: address.clone(), owner: ConflictOwner::Container(held.id.clone()) })?;
        if is_active(&held) {
            self.stop(id).await?;
        }
        if name_of(&held) == Some(&address) { Ok(()) } else { self.rename(id, &address).await }
    }

    pub async fn switch_to_retained(&self, project: &Project, current: Option<&ContainerInspectResponse>, retained: &ContainerInspectResponse) -> Result<(), NEVec<DockerError>> {
        let stopping = current.filter(|current| must_stop_before(current, retained)).map(id_of).transpose()?;
        let id = id_of(retained)?;
        if let Some(stopped) = stopping {
            self.stop(stopped).await?;
        }
        let starting = !is_running(retained);
        let started = async {
            if starting {
                self.api().start_container(id, None).await.map_err(DockerError::from)?;
            }
            self.wait_ready_as_recorded(project, retained).await
        }
        .await;
        let Err(mut failures) = started else { return Ok(()) };
        let undone = async {
            if starting || stopping.is_some() {
                self.stop(id).await?;
            }
            if let Some(stopped) = stopping {
                self.api().start_container(stopped, None).await?;
            }
            Ok::<_, DockerError>(())
        };
        failures.extend(undone.await.err());
        Err(failures)
    }
}

#[must_use]
pub fn must_stop_before(current: &ContainerInspectResponse, next: &ContainerInspectResponse) -> bool { current.id != next.id && is_active(current) && !Occupancy::from(next).can_run_beside(current) }
