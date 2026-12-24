mod occupancy;
mod recovery;
mod transactions;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use bollard::container::StartContainerResult;
use bollard::models::{ContainerCreateBody, ContainerInspectResponse, ContainerUpdateBody, EndpointSettings, Mount, MountPoint, MountType, MountVolumeOptions, RestartPolicy, RestartPolicyNameEnum};
use futures::future::{self, OptionFuture};
use nonempty_collections::{NEVec, NonEmptyIterator};
use uuid::Uuid;

pub(crate) use self::occupancy::Occupancy;
use self::occupancy::is_same_storage;
pub use self::occupancy::must_stop_before;
use self::transactions::{Mark, Phase, address, key};
pub(crate) use self::transactions::{Settlement, Transaction, Transactions};
use crate::client::Docker;
use crate::containers::comparison::Difference;
use crate::containers::{ContainerSpec, auto_removes, id_of, is_active, labels, name_of};
use crate::errors::{Conflict, ConflictOwner, DockerError};
use crate::projects::plan::Resource;
use crate::projects::{Label, Project};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Retention {
    #[default]
    Remove,
    Keep,
    KeepRunning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handover {
    Resume,
    Complete,
    Archive,
    RollBack,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub spec: ContainerSpec,
    pub predecessor: Option<String> = None,
    pub reasons: Vec<Difference> = Vec::new(),
}

struct Replacement<'run> {
    docker: &'run Docker,
    project: &'run Project,
    name: &'run str,
    token: String,
    retention: Retention,
    members: Vec<(&'run ContainerSpec, Option<ContainerInspectResponse>)>,
}

impl Replacement<'_> {
    async fn run(&self) -> Result<Vec<String>, NEVec<DockerError>> {
        let mut candidates = Vec::new();
        for (position, (spec, predecessor)) in self.members.iter().enumerate() {
            let (id, serves) = self.candidate(position, spec, predecessor.as_ref()).await?;
            candidates.push((*spec, id, serves));
        }
        self.stage_predecessors(matches!(candidates.as_slice(), [(_, _, true)])).await?;
        for (spec, id, _) in candidates.iter().filter(|(spec, _, serves)| spec.started && !serves) {
            self.docker.launch(id).await?;
            self.docker.wait_ready(spec, id).await?;
        }
        for (spec, id, _) in &candidates {
            self.docker.rename(id, &spec.name).await?;
        }
        Ok(candidates.into_iter().map(|(_, id, _)| id).collect())
    }

    async fn candidate(&self, position: usize, spec: &ContainerSpec, predecessor: Option<&ContainerInspectResponse>) -> Result<(String, bool), NEVec<DockerError>> {
        let Self { docker, project, name, token, retention, members } = self;
        let (mut body, volumes) = docker.container_body(spec).await?;
        inherit_storage(spec, &mut body, &volumes, predecessor.and_then(|held| held.mounts.as_deref()).unwrap_or_default())?;
        let key = key(name);
        let mark = Mark { position, total: members.len(), started: spec.started, kept: *retention != Retention::Remove };
        body.labels.get_or_insert_default().insert(project.namespace.key(Label::Replacement), format!("{key}.{token}.{mark}"));
        let serves = spec.started && members.len() == 1 && predecessor.is_some_and(|held| Occupancy::from(&body).can_run_beside(held));
        (*retention != Retention::KeepRunning || serves || !predecessor.is_some_and(is_active)).ok_or_else(|| DockerError::Unretainable { name: spec.name.clone() })?;
        let (aliases, restart_policy) = if serves { on_probation(&mut body) } else { Default::default() };
        let id = docker.create_named(spec, &address(project, (&key, token), Phase::Incoming, position, &spec.name), body).await?;
        for path in spec.uploads.iter().filter(|upload| upload.exclusive).map(|upload| &upload.path) {
            docker.file_status(&id, path).await?.is_none().ok_or_else(|| DockerError::Occupied { name: spec.name.clone(), path: path.clone() })?;
        }
        docker.upload(&id, &spec.uploads).await?;
        if serves {
            docker.launch(&id).await?;
            docker.wait_ready(spec, &id).await?;
            if !aliases.is_empty() {
                docker.attach_aliases(&id, &aliases).await?;
                docker.wait_ready(spec, &id).await?;
            }
            if restart_policy.is_some() {
                docker.update(&id, ContainerUpdateBody { restart_policy, ..ContainerUpdateBody::default() }).await?;
            }
        }
        Ok((id, serves))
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
        docker.remove_predecessors(project, token, staged.iter().map(|(_, id, _)| *id)).await
    }
}

fn on_probation(body: &mut ContainerCreateBody) -> (BTreeMap<String, EndpointSettings>, Option<RestartPolicy>) {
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
    pub async fn replace(&self, members: NEVec<Member>) -> Result<Vec<String>, NEVec<DockerError>> {
        let ContainerSpec { project, name, .. } = &members.first().spec;
        let containers = self.scoped_containers(project).await?;
        match Transactions::listed(project, &containers).of(name)? {
            Some(transaction) if transaction.settlement == Settlement::Kept => return Err(DockerError::from(Conflict { name: name.clone(), owner: ConflictOwner::Replacement }).into()),
            Some(transaction) => self.settled(project, transaction, Handover::Resume).await?,
            None => (),
        }
        let retention = *members.nonempty_iter().map(|member| &member.spec.retention).max();
        let resolved = future::join_all(members.iter().map(async |member| Ok::<_, DockerError>((&member.spec, self.predecessor(member, retention).await?)))).await;
        let resolved = resolved.into_iter().collect::<Result<Vec<_>, _>>()?;
        let token = match resolved.iter().find_map(|(_, held)| held.as_ref()) {
            Some(held) => id_of(held)?.to_owned(),
            None => Uuid::new_v4().simple().to_string(),
        };
        let replacement = Replacement { docker: self, project, name, token, retention, members: resolved };
        let installed = match Box::pin(replacement.run()).await {
            Ok(installed) => installed,
            Err(mut failures) => {
                failures.extend(Box::pin(self.settle(project, name, Handover::Resume)).await.err().into_iter().flatten());
                return Err(failures);
            }
        };
        if retention == Retention::Remove {
            replacement.commit().await?;
        }
        Ok(installed)
    }

    async fn predecessor(&self, Member { spec, predecessor, .. }: &Member, retention: Retention) -> Result<Option<ContainerInspectResponse>, DockerError> {
        let (current, stated) = future::join(self.container(&spec.name), OptionFuture::from(predecessor.as_ref().map(|id| self.container(id)))).await;
        let (current, stated) = (current?, stated.transpose()?.flatten());
        if let Some(foreign) = [&current, &stated].into_iter().flatten().find(|held| !spec.project.shares(labels(held))) {
            return Err(Conflict { name: spec.name.clone(), owner: ConflictOwner::Container(foreign.id.clone()) }.into());
        }
        let taken = current.is_some_and(|current| stated.as_ref().is_none_or(|stated| stated.id != current.id));
        (!taken).ok_or_else(|| DockerError::InputChanged { resource: Resource::Container(spec.name.clone()) })?;
        let kept = retention == Retention::Remove || !stated.as_ref().is_some_and(|held| auto_removes(held.host_config.as_ref()));
        kept.then_some(stated).ok_or_else(|| DockerError::Unretainable { name: spec.name.clone() })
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

fn inherit_storage(spec: &ContainerSpec, body: &mut ContainerCreateBody, declared: &[String], previous: &[MountPoint]) -> Result<(), DockerError> {
    let volumes = previous.iter().filter(|mount| mount.typ.as_deref() == Some("volume")).filter_map(|mount| Some((mount.name.clone()?, mount.destination.clone()?, mount.rw)));
    let volumes = volumes.collect::<Vec<_>>();
    let mounts = body.host_config.get_or_insert_default().mounts.get_or_insert_default();
    let populated = mounts.iter_mut().filter(|mount| mount.typ == Some(MountType::VOLUME) && volumes.iter().any(|(source, ..)| mount.source.as_ref() == Some(source)));
    populated.for_each(|mount| mount.volume_options.get_or_insert_default().no_copy = Some(true));
    let stated = mounts.iter().filter_map(|mount| mount.target.clone()).collect::<BTreeSet<_>>();
    let inherited = volumes.into_iter().filter(|(_, target, _)| declared.contains(target) && !stated.contains(target));
    mounts.extend(inherited.map(|(source, target, writable)| Mount {
        typ: Some(MountType::VOLUME),
        source: Some(source),
        target: Some(target),
        read_only: writable.map(|writable| !writable),
        volume_options: Some(MountVolumeOptions { no_copy: Some(true), ..MountVolumeOptions::default() }),
        ..Mount::default()
    }));
    let mut shared = mounts.iter().filter(|mount| previous.iter().any(|held| is_same_storage(mount.typ, mount.source.as_deref(), held))).filter_map(|mount| mount.target.as_deref());
    let overwritten = shared.find_map(|target| spec.uploads.iter().find(|upload| Path::new(&upload.path).starts_with(target)));
    overwritten.map_or(Ok(()), |upload| Err(DockerError::SharedUpload { name: spec.name.clone(), path: upload.path.clone() }))
}
