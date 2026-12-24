mod occupancy;
mod recovery;
mod transactions;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use bollard::container::StartContainerResult;
use bollard::models::{ContainerCreateBody, ContainerInspectResponse, ContainerUpdateBody, EndpointSettings, Mount, MountPoint, MountType, MountVolumeOptions, RestartPolicy, RestartPolicyNameEnum};
use futures::future;
use nonempty_collections::{NEVec, nev};
use tokio::sync::RwLock;
use uuid::Uuid;

pub use self::occupancy::must_stop_before;
use self::occupancy::{Occupancy, is_same_storage};
pub(crate) use self::transactions::Transactions;
use self::transactions::{Mark, Phase, address, key};
use crate::client::Docker;
use crate::containers::{ContainerSpec, auto_removes, id_of, is_active, labels, name_of};
use crate::errors::{Conflict, ConflictOwner, DockerError};
use crate::projects::plan::{Change, Inputs, Resource};
use crate::projects::{Label, Project};

// --- [TYPES] ---------------------------------------------------------------------------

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

#[derive(Debug)]
pub struct Failure<E> {
    pub cause: E,
    pub recovery: Result<(), NEVec<DockerError>>,
}

impl From<Failure<Self>> for NEVec<DockerError> {
    fn from(Failure { mut cause, recovery }: Failure<Self>) -> Self {
        cause.extend(recovery.err().into_iter().flatten());
        cause
    }
}

struct Candidate<'spec> {
    spec: &'spec ContainerSpec,
    id: String,
    beside: bool,
    restart_policy: Option<RestartPolicy>,
}

impl Candidate<'_> {
    const fn is_started(&self) -> bool { self.beside && self.spec.started }
}

struct Replacement<'run> {
    docker: &'run Docker,
    project: &'run Project,
    name: &'run str,
    token: String,
    retention: Retention,
    inputs: &'run RwLock<Inputs>,
    members: Vec<(&'run ContainerSpec, Option<ContainerInspectResponse>)>,
}

impl Replacement<'_> {
    async fn run<E>(&self, prepare: impl AsyncFn(&ContainerSpec, &str) -> Result<(), E>, mut ready: impl AsyncFnMut(&ContainerSpec, &str) -> Result<(), E>) -> Result<Vec<String>, E>
    where E: From<DockerError> {
        let mut candidates = Vec::new();
        for (position, (spec, predecessor)) in self.members.iter().enumerate() {
            candidates.push(self.candidate(position, spec, predecessor.as_ref(), &prepare, &mut ready).await?);
        }
        let overlaps = matches!(candidates.as_slice(), [Candidate { beside: true, .. }]);
        self.stage_predecessors(overlaps).await?;
        for candidate @ Candidate { spec, id, restart_policy, .. } in candidates.iter().filter(|candidate| candidate.spec.started) {
            if !candidate.is_started() {
                self.docker.launch(id).await?;
            }
            if !(candidate.is_started() && overlaps) {
                ready(spec, id).await?;
            }
            if restart_policy.is_some() {
                self.docker.update(id, ContainerUpdateBody { restart_policy: restart_policy.clone(), ..ContainerUpdateBody::default() }).await?;
            }
        }
        for Candidate { spec, id, .. } in &candidates {
            self.docker.rename(id, &spec.name).await?;
        }
        Ok(candidates.into_iter().map(|candidate| candidate.id).collect())
    }

    async fn candidate<'spec, E: From<DockerError>>(
        &self,
        position: usize,
        spec: &'spec ContainerSpec,
        predecessor: Option<&ContainerInspectResponse>,
        prepare: &impl AsyncFn(&ContainerSpec, &str) -> Result<(), E>,
        ready: &mut impl AsyncFnMut(&ContainerSpec, &str) -> Result<(), E>,
    ) -> Result<Candidate<'spec>, E> {
        let Self { docker, project, name, token, retention, members, inputs } = self;
        let same_name = predecessor.filter(|held| name_of(held) == Some(&spec.name));
        let (mut body, volumes) = docker.container_body(spec, inputs).await?;
        let inherited = inherit_storage(spec, &mut body, &volumes, same_name.and_then(|held| held.mounts.as_deref()).unwrap_or_default())?;
        let key = key(name);
        let mark = Mark { position, total: members.len(), started: spec.started, kept: *retention != Retention::Remove };
        body.labels.get_or_insert_default().insert(project.namespace.key(Label::Replacement), format!("{key}.{token}.{mark}"));
        let beside = members.len() == 1 && predecessor.is_some_and(|held| Occupancy::from(&body).can_run_beside(held));
        let early = beside && spec.started;
        (*retention != Retention::KeepRunning || early || !predecessor.is_some_and(is_active)).ok_or_else(|| DockerError::Unretainable { name: spec.name.clone() })?;
        let detached = early.then(|| detach_aliases(&mut body));
        let is_inherited = |mount: &Mount| inherited.iter().any(|(source, target)| mount.source.as_ref() == Some(source) && mount.target.as_ref() == Some(target));
        let id = docker.create_named(spec, &address(project, (&key, token), Phase::Incoming, position, &spec.name), body, is_inherited, inputs).await?;
        prepare(spec, &id).await?;
        docker.upload(&id, &spec.uploads).await?;
        let Some((aliases, restart_policy)) = detached else { return Ok(Candidate { spec, id, beside, restart_policy: None }) };
        docker.launch(&id).await?;
        ready(spec, &id).await?;
        if !aliases.is_empty() {
            docker.attach_aliases(&id, &aliases).await?;
            ready(spec, &id).await?;
        }
        Ok(Candidate { spec, id, beside, restart_policy })
    }

    fn predecessors(&self) -> impl DoubleEndedIterator<Item = (usize, &ContainerInspectResponse)> {
        self.members.iter().enumerate().filter_map(|(position, (_, held))| Some((position, held.as_ref()?)))
    }

    async fn stage_predecessors(&self, overlaps: bool) -> Result<(), DockerError> {
        let Self { docker, project, name, token, .. } = self;
        for (position, held) in self.predecessors().rev() {
            let id = id_of(held)?;
            if auto_removes(held.host_config.as_ref()) {
                docker.stop_and_remove(id).await?;
                continue;
            }
            let phase = if is_active(held) { Phase::Running } else { Phase::Stopped };
            docker.rename(id, &address(project, (&key(name), token), phase, position, name_of(held).unwrap_or_default())).await?;
            if !overlaps {
                docker.stop(id).await?;
            }
        }
        Ok(())
    }

    async fn commit(&self) -> Result<(), NEVec<DockerError>> {
        let Self { docker, project, name, token, .. } = self;
        let staged = self.predecessors().filter(|(_, held)| !auto_removes(held.host_config.as_ref())).map(|(position, held)| Ok((position, id_of(held)?, held)));
        let staged = staged.collect::<Result<Vec<_>, DockerError>>()?;
        for (position, id, held) in staged.iter().filter(|(_, id, _)| id == token) {
            docker.rename(id, &address(project, (&key(name), token), Phase::Committed, *position, name_of(held).unwrap_or_default())).await?;
        }
        docker.remove_predecessors(token, staged.iter().map(|(_, id, _)| *id)).await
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

impl Docker {
    pub async fn replace<E: From<DockerError> + From<NEVec<DockerError>>>(
        &self,
        project: &Project,
        name: &str,
        members: NEVec<Member<'_>>,
        retention: Retention,
        prepare: impl AsyncFn(&ContainerSpec, &str) -> Result<(), E>,
        ready: impl AsyncFnMut(&ContainerSpec, &str) -> Result<(), E>,
    ) -> Result<Vec<String>, Failure<E>> {
        self.replace_with_inputs(project, name, members, (retention, &RwLock::default()), prepare, ready).await
    }

    async fn replace_with_inputs<E: From<DockerError> + From<NEVec<DockerError>>>(
        &self,
        project: &Project,
        name: &str,
        members: NEVec<Member<'_>>,
        (retention, inputs): (Retention, &RwLock<Inputs>),
        prepare: impl AsyncFn(&ContainerSpec, &str) -> Result<(), E>,
        ready: impl AsyncFnMut(&ContainerSpec, &str) -> Result<(), E>,
    ) -> Result<Vec<String>, Failure<E>> {
        let refused = |failure: DockerError| Failure { cause: E::from(failure), recovery: Ok(()) };
        let resolved = future::join_all(members.into_iter().map(async |member| Ok::<_, DockerError>((member.spec, self.predecessor(project, &member, retention).await?))))
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .map_err(refused)?;
        self.replace_resolved(project, name, resolved, (retention, inputs), prepare, ready).await
    }

    async fn replace_resolved<E: From<DockerError> + From<NEVec<DockerError>>>(
        &self,
        project: &Project,
        name: &str,
        resolved: Vec<(&ContainerSpec, Option<ContainerInspectResponse>)>,
        (retention, inputs): (Retention, &RwLock<Inputs>),
        prepare: impl AsyncFn(&ContainerSpec, &str) -> Result<(), E>,
        ready: impl AsyncFnMut(&ContainerSpec, &str) -> Result<(), E>,
    ) -> Result<Vec<String>, Failure<E>> {
        let refused = |failure: DockerError| Failure { cause: E::from(failure), recovery: Ok(()) };
        let token = match resolved.iter().find_map(|(_, held)| held.as_ref()) {
            Some(held) => id_of(held).map_err(refused)?.to_owned(),
            None => Uuid::new_v4().simple().to_string(),
        };
        let replacement = Replacement { docker: self, project, name, token, retention, inputs, members: resolved };
        let containers = match Box::pin(replacement.run(prepare, ready)).await {
            Ok(containers) => containers,
            Err(cause) => return Err(Failure { cause, recovery: Box::pin(self.recover_replacements(project, Some(name))).await }),
        };
        if retention == Retention::Remove {
            replacement.commit().await.map_err(|failures| Failure { cause: E::from(failures), recovery: Ok(()) })?;
        }
        Ok(containers)
    }

    async fn predecessor(&self, project: &Project, Member { spec, predecessor }: &Member<'_>, retention: Retention) -> Result<Option<ContainerInspectResponse>, DockerError> {
        let taken = |id: Option<String>| Conflict { name: spec.name.clone(), owner: ConflictOwner::Container(id) };
        let previous = match (self.container(&spec.name).await?, predecessor) {
            (Some(current), Some(id)) if current.id.as_deref() == Some(id.as_str()) => Some(current),
            (Some(current), Some(id)) => {
                let previous = self.container(id).await?.ok_or_else(|| DockerError::missing(&spec.name))?;
                Some((previous.id == current.id).then_some(previous).ok_or_else(|| taken(current.id))?)
            }
            (Some(current), None) => return Err(taken(current.id).into()),
            (None, Some(id)) => Some(self.container(id).await?.ok_or_else(|| DockerError::missing(&spec.name))?),
            (None, None) => None,
        };
        if let Some(previous) = &previous {
            validate_predecessor(project, spec, previous, retention)?;
        }
        Ok(previous)
    }

    async fn replace_ready(&self, project: &Project, name: &str, members: NEVec<Member<'_>>, retention: Retention, inputs: &RwLock<Inputs>) -> Result<(), NEVec<DockerError>> {
        let ready = async |member: &ContainerSpec, candidate: &str| self.wait_ready(member, candidate).await;
        Ok(self.replace_with_inputs(project, name, members, (retention, inputs), async |_, _| Ok(()), ready).await.map(drop)?)
    }

    pub(super) async fn replace_set(&self, project: &Project, name: &str, changes: NEVec<Change>, inputs: &RwLock<Inputs>) -> Result<(), NEVec<DockerError>> {
        self.recover_replacements(project, Some(name)).await?;
        let (installs, others): (Vec<_>, Vec<_>) = changes.into_iter().partition(|change| change.installs().is_some());
        for change in others {
            Box::pin(self.apply_change_with_inputs(project, change, Retention::Remove, inputs)).await?;
        }
        let members = installs.iter().filter_map(|change| match change {
            Change::Create(spec) => Some(Member { spec, predecessor: None }),
            Change::Recreate { id, spec, .. } => Some(Member { spec, predecessor: Some(id.clone()) }),
            _ => None,
        });
        match NEVec::try_from_vec(members.collect()) {
            Some(members) => self.replace_ready(project, name, members, Retention::Remove, inputs).await,
            None => Ok(()),
        }
    }

    pub(super) async fn recreate(&self, spec: &ContainerSpec, id: &str, retention: Retention, inputs: &RwLock<Inputs>) -> Result<(), NEVec<DockerError>> {
        self.recover_replacements(&spec.project, Some(&spec.name)).await?;
        match self.container(&spec.name).await? {
            Some(held) if held.id.as_deref() == Some(id) => {
                validate_predecessor(&spec.project, spec, &held, retention)?;
                let ready = async |member: &ContainerSpec, candidate: &str| self.wait_ready(member, candidate).await;
                Ok(self.replace_resolved(&spec.project, &spec.name, vec![(spec, Some(held))], (retention, inputs), async |_, _| Ok(()), ready).await.map(drop)?)
            }
            Some(held) if spec.project.matches(labels(&held)) => {
                let pinned = inputs.read().await;
                let attached = held.network_settings.as_ref().and_then(|settings| settings.networks.as_ref());
                let same = spec.networks().all(|(name, _)| {
                    pinned.network(name).is_none_or(|expected| attached.and_then(|networks| networks.get(name)).and_then(|endpoint| endpoint.network_id.as_deref()) == Some(expected))
                });
                drop(pinned);
                let plan = self.plan_container(spec, &held).await?;
                (same && !matches!(plan, Change::Recreate { .. })).ok_or_else(|| DockerError::InputChanged { resource: Resource::Container(spec.name.clone()) })?;
                match plan {
                    Change::Start { update: Some(body), .. } | Change::Update { body, .. } => self.update(id_of(&held)?, *body).await?,
                    _ => (),
                }
                self.start(spec, id_of(&held)?).await
            }
            None if auto_removes(spec.body.host_config.as_ref()) && self.container(id).await?.is_none() => self.install(spec, inputs).await,
            _ => self.replace_ready(&spec.project, &spec.name, nev![Member { spec, predecessor: Some(id.to_owned()) }], retention, inputs).await,
        }
    }

    pub(super) async fn install(&self, spec: &ContainerSpec, inputs: &RwLock<Inputs>) -> Result<(), NEVec<DockerError>> {
        let (body, _) = self.container_body(spec, inputs).await?;
        if spec.uploads.is_empty() {
            return self.start(spec, &self.create_named(spec, &spec.name, body, |_| false, inputs).await?).await;
        }
        let staged = address(&spec.project, (&key(&spec.name), &Uuid::new_v4().simple().to_string()), Phase::Incoming, 0, &spec.name);
        let id = self.create_named(spec, &staged, body, |_| false, inputs).await?;
        let prepared = async {
            self.upload(&id, &spec.uploads).await?;
            self.rename(&id, &spec.name).await
        };
        match prepared.await {
            Ok(()) => self.start(spec, &id).await,
            Err(failure) => Err(NEVec::from((failure, self.remove(&id).await.err().into_iter().collect()))),
        }
    }

    pub async fn start(&self, spec: &ContainerSpec, id: &str) -> Result<(), NEVec<DockerError>> {
        if !spec.started {
            return Ok(());
        }
        let started = self.launch(id).await?;
        match self.wait_ready(spec, id).await {
            Err(mut failures) if started == StartContainerResult::Started => {
                failures.extend(self.stop(id).await.err());
                Err(failures)
            }
            outcome => outcome,
        }
    }
}

fn validate_predecessor(project: &Project, spec: &ContainerSpec, previous: &ContainerInspectResponse, retention: Retention) -> Result<(), DockerError> {
    project.shares(labels(previous)).ok_or_else(|| Conflict { name: spec.name.clone(), owner: ConflictOwner::Container(previous.id.clone()) })?;
    (retention == Retention::Remove || !auto_removes(previous.host_config.as_ref())).ok_or_else(|| DockerError::Unretainable { name: spec.name.clone() })
}

fn inherit_storage(spec: &ContainerSpec, body: &mut ContainerCreateBody, declared: &[String], previous: &[MountPoint]) -> Result<Vec<(String, String)>, DockerError> {
    if previous.is_empty() {
        return Ok(Vec::new());
    }
    let volumes =
        previous.iter().filter(|mount| mount.typ.as_deref() == Some("volume")).filter_map(|mount| Some((mount.name.as_deref()?, mount.destination.as_deref()?, mount.rw))).collect::<Vec<_>>();
    let mounts = body.host_config.get_or_insert_default().mounts.get_or_insert_default();
    let populated = mounts.iter_mut().filter(|mount| mount.typ == Some(MountType::VOLUME) && volumes.iter().any(|(source, ..)| mount.source.as_deref() == Some(source)));
    populated.for_each(|mount| mount.volume_options.get_or_insert_default().no_copy = Some(true));
    let inherited =
        volumes.into_iter().filter(|(_, target, _)| declared.iter().any(|declared| declared == *target) && !mounts.iter().any(|mount| mount.target.as_deref() == Some(target))).collect::<Vec<_>>();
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
    Ok(inherited.into_iter().map(|(source, target, _)| (source.to_owned(), target.to_owned())).collect())
}
