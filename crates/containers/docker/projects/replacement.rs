mod occupancy;
mod transactions;

use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use bollard::container::StartContainerResult;
use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum, ContainerUpdateBody, EndpointSettings, Mount, MountPoint, MountType, MountVolumeOptions, RestartPolicy,
    RestartPolicyNameEnum,
};
use futures::future::{self, OptionFuture};
use nonempty_collections::{NEVec, NonEmptyIterator};

pub(crate) use self::occupancy::Occupancy;
use self::occupancy::is_same_storage;
pub use self::occupancy::must_stop_before;
pub(crate) use self::transactions::{Record, Transaction};
use self::transactions::{Stage, retained_address, staged_address};
use crate::client::Docker;
use crate::containers::comparison::Difference;
use crate::containers::health::recorded_probe;
use crate::containers::{ContainerSpec, auto_removes, id_of, is_active, is_running, labels, name_of};
use crate::errors::{Conflict, ConflictOwner, DockerError, all};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Switch {
    pub started: Option<String>,
    pub stopped: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REPLACEMENT]

impl Docker {
    pub async fn replace(&self, members: NEVec<Member>) -> Result<Vec<String>, NEVec<DockerError>> {
        let ContainerSpec { project, name, .. } = &members.first().spec;
        if let Some(earlier) = self.transactions(project).await?.into_iter().find(|transaction| transaction.concerns(name)) {
            (!earlier.is_kept()).ok_or_else(|| earlier.conflict(ConflictOwner::Replacement))?;
            Box::pin(self.settled(project, &earlier, Handover::Resume)).await?;
        }
        let retention = *members.nonempty_iter().map(|member| &member.spec.retention).max();
        let resolved =
            future::join_all(members.iter().map(async |member| Ok::<_, DockerError>((&member.spec, self.predecessor(member, retention).await?)))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let predecessors = resolved.iter().filter(|(_, held)| held.as_ref().is_some_and(|held| !auto_removes(held.host_config.as_ref()))).count();
        match Box::pin(self.install(&Transaction::identify(name, predecessors, retention), retention, &resolved)).await {
            Ok(installed) if retention == Retention::Remove => self.settle(project, name, Handover::Complete).await.map(|()| installed),
            Ok(installed) => Ok(installed),
            Err(mut failures) => {
                failures.extend(self.settle(project, name, Handover::RollBack).await.err().into_iter().flatten());
                Err(failures)
            }
        }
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

    async fn install(&self, transaction: &str, retention: Retention, members: &[(&ContainerSpec, Option<ContainerInspectResponse>)]) -> Result<Vec<String>, NEVec<DockerError>> {
        let requested = future::join_all(members.iter().zip(0_usize..).map(async |((spec, predecessor), position)| {
            let (mut body, volumes) = self.container_body(spec).await?;
            inherit_storage(spec, &mut body, &volumes, predecessor.as_ref().and_then(|held| held.mounts.as_deref()).unwrap_or_default())?;
            body.labels.get_or_insert_default().insert(spec.project.namespace.key(Label::Replacement), format!("{transaction}.{position}"));
            Ok::<_, DockerError>(body)
        }));
        let bodies = requested.await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let overlaps = matches!((members, bodies.as_slice()), ([(spec, Some(held))], [body]) if spec.started && Occupancy::from(body).can_run_beside(held));
        let interrupted = members.iter().find(|(_, held)| retention == Retention::KeepRunning && !overlaps && held.as_ref().is_some_and(is_active));
        interrupted.map_or(Ok(()), |(spec, _)| Err(DockerError::Unretainable { name: spec.name.clone() }))?;
        let mut candidates = Vec::new();
        for (position, ((spec, _), mut body)) in iter::zip(members, bodies).enumerate() {
            let (aliases, restart_policy) = if overlaps { on_probation(&mut body) } else { Default::default() };
            let id = self.create_named(spec, &staged_address(&spec.project, transaction, Stage::Incoming, position, &spec.name), body).await?;
            for path in spec.uploads.iter().filter(|upload| upload.exclusive).map(|upload| &upload.path) {
                self.file_status(&id, path).await?.is_none().ok_or_else(|| DockerError::Occupied { name: spec.name.clone(), path: path.clone() })?;
            }
            self.upload(&id, &spec.uploads).await?;
            if overlaps {
                self.start(spec, &id).await?;
            }
            if !aliases.is_empty() {
                self.attach_aliases(&id, &aliases).await?;
                self.wait_ready(spec, &id).await?;
            }
            if restart_policy.is_some() {
                self.api().update_container(&id, ContainerUpdateBody { restart_policy, ..ContainerUpdateBody::default() }).await.map_err(DockerError::from)?;
            }
            candidates.push((*spec, id));
        }
        for (position, (spec, held)) in members.iter().enumerate().rev() {
            let Some(held) = held else { continue };
            let id = id_of(held)?;
            if auto_removes(held.host_config.as_ref()) {
                self.stop_and_remove(id).await?;
                continue;
            }
            let stage = if is_active(held) { Stage::Running } else { Stage::Stopped };
            self.rename(id, &staged_address(&spec.project, transaction, stage, position, name_of(held).unwrap_or_default())).await?;
            if !overlaps {
                self.stop(id).await?;
            }
        }
        for (spec, id) in candidates.iter().filter(|_| !overlaps) {
            self.start(spec, id).await?;
        }
        for (spec, id) in &candidates {
            self.rename(id, &spec.name).await?;
        }
        Ok(candidates.into_iter().map(|(_, id)| id).collect())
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

// --- [SETTLEMENT]

impl Docker {
    pub async fn predecessors(&self, project: &Project, name: &str) -> Result<Vec<String>, DockerError> {
        let transactions = self.transactions(project).await?;
        Ok(transactions.iter().filter(|transaction| transaction.concerns(name)).flat_map(Transaction::predecessors).map(|record| record.id.clone()).collect())
    }

    pub async fn settle(&self, project: &Project, name: &str, handover: Handover) -> Result<(), NEVec<DockerError>> {
        self.settle_each(project, handover, |transaction| transaction.concerns(name)).await
    }

    pub async fn recover_replacements(&self, project: &Project, is_selected: impl Fn(&str) -> bool) -> Result<(), NEVec<DockerError>> {
        self.settle_each(project, Handover::Resume, |transaction| is_selected(transaction.name())).await
    }

    async fn settle_each(&self, project: &Project, handover: Handover, selects: impl Fn(&Transaction) -> bool) -> Result<(), NEVec<DockerError>> {
        let mut failures = Vec::new();
        for transaction in self.transactions(project).await?.iter().filter(|transaction| selects(transaction)) {
            failures.extend(Box::pin(self.settled(project, transaction, handover)).await.err().into_iter().flatten());
        }
        all(failures)
    }

    async fn settled(&self, project: &Project, transaction: &Transaction, handover: Handover) -> Result<(), NEVec<DockerError>> {
        match handover {
            Handover::Resume if transaction.is_kept() => Ok(()),
            Handover::Resume if transaction.has_lost_predecessors() => self.finish(project, transaction, handover).await,
            Handover::Resume if transaction.is_installed() => match self.confirm(project, transaction).await {
                Ok(()) => self.finish(project, transaction, handover).await,
                Err(failures) if failures.iter().all(|failure| matches!(failure, DockerError::NotReady { .. } | DockerError::Missing { .. })) => {
                    tracing::warn!(name = transaction.name(), failure = %failures.first(), "rolling back an interrupted replacement that is no longer ready");
                    self.restore(project, transaction).await
                }
                Err(failures) => Err(failures),
            },
            Handover::Complete | Handover::Archive if transaction.is_installed() => self.finish(project, transaction, handover).await,
            Handover::Complete | Handover::Archive => Err(transaction.conflict(ConflictOwner::Replacement).into()),
            Handover::RollBack if transaction.has_lost_predecessors() => Err(transaction.conflict(ConflictOwner::Replacement).into()),
            Handover::Resume | Handover::RollBack => self.restore(project, transaction).await,
        }
    }

    async fn confirm(&self, project: &Project, transaction: &Transaction) -> Result<(), NEVec<DockerError>> {
        for record in transaction.candidates() {
            let held = self.container(&record.id).await?.ok_or_else(|| DockerError::missing(&record.name))?;
            if held.state.as_ref().is_none_or(|state| state.status != Some(ContainerStateStatusEnum::CREATED)) {
                Box::pin(self.wait_ready_as_recorded(project, &held)).await?;
            }
        }
        Ok(())
    }

    async fn finish(&self, project: &Project, transaction: &Transaction, handover: Handover) -> Result<(), NEVec<DockerError>> {
        for record in transaction.candidates().filter(|record| record.stage.is_some()) {
            self.rename(&record.id, &record.name).await?;
        }
        let successors = future::join_all(transaction.candidates().map(|record| self.container(&record.id))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let carried = successors.into_iter().flatten().flat_map(|held| held.mounts.into_iter().flatten()).filter_map(|mount| mount.name).collect::<BTreeSet<_>>();
        let leaving = transaction.predecessors().rev().filter(|_| handover != Handover::Resume || !transaction.keeps_predecessors());
        for Record { id, .. } in leaving {
            self.drain_and_stop(project, id).await?;
            match handover {
                Handover::Archive => self.retain(project, id).await?,
                _ => self.stop_and_retire(id, &carried).await?,
            }
        }
        Ok(())
    }

    async fn restore(&self, project: &Project, transaction: &Transaction) -> Result<(), NEVec<DockerError>> {
        for Record { id, position, name, .. } in transaction.candidates().filter(|record| record.stage.is_none()) {
            self.rename(id, &staged_address(project, &transaction.id, Stage::Incoming, *position, name)).await?;
        }
        let previous = transaction.predecessors().map(async |record| Ok::<_, DockerError>((record, self.container(&record.id).await?.ok_or_else(|| DockerError::missing(&record.name))?)));
        let previous = future::join_all(previous).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let overlaps = !previous.is_empty() && previous.iter().all(|(_, held)| is_running(held));
        let remove = async || {
            for record in transaction.candidates().rev() {
                if overlaps && record.stage.is_none() {
                    self.drain_and_stop(project, &record.id).await?;
                }
                self.stop_and_remove(&record.id).await?;
            }
            Ok::<_, DockerError>(())
        };
        if !overlaps {
            remove().await?;
        }
        let mut failures = Vec::new();
        for (record, held) in &previous {
            if record.was_running() {
                self.launch(&record.id).await?;
            }
            self.rename(&record.id, &record.name).await?;
            if record.was_running() {
                failures.extend(self.wait_ready_as_recorded(project, held).await.err().into_iter().flatten());
            }
        }
        if overlaps && failures.is_empty() {
            remove().await?;
        }
        all(failures)
    }
}

// --- [RETENTION]

impl Docker {
    pub async fn retain(&self, project: &Project, id: &str) -> Result<(), DockerError> {
        let held = self.container(id).await?.ok_or_else(|| DockerError::missing(id))?;
        let address = retained_address(project, id);
        let owned = held.id.as_deref() == Some(id) && project.matches(labels(&held)) && !auto_removes(held.host_config.as_ref());
        owned.ok_or_else(|| Conflict { name: address.clone(), owner: ConflictOwner::Container(held.id.clone()) })?;
        self.stop(id).await?;
        if name_of(&held) == Some(&address) { Ok(()) } else { self.rename(id, &address).await }
    }

    pub async fn switch_to_retained(&self, project: &Project, current: Option<&ContainerInspectResponse>, retained: &ContainerInspectResponse) -> Result<Switch, NEVec<DockerError>> {
        self.acquire_probe(&recorded_probe(project, retained)?).await?;
        let id = id_of(retained)?;
        let stopped = current.filter(|current| must_stop_before(current, retained)).map(id_of).transpose()?.map(str::to_owned);
        if let Some(stopping) = &stopped {
            self.stop(stopping).await?;
        }
        let mut switch = Switch { started: None, stopped };
        let ready = async {
            switch.started = (self.launch(id).await? == StartContainerResult::Started).then(|| id.to_owned());
            self.wait_ready_as_recorded(project, retained).await
        };
        match ready.await {
            Ok(()) => Ok(switch),
            Err(mut failures) => {
                failures.extend(self.switch_back(&switch).await.err());
                Err(failures)
            }
        }
    }

    pub async fn switch_back(&self, Switch { started, stopped }: &Switch) -> Result<(), DockerError> {
        if let Some(id) = started {
            self.stop(id).await?;
        }
        if let Some(id) = stopped {
            self.launch(id).await?;
        }
        Ok(())
    }
}

// --- [REQUESTS]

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
