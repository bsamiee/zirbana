mod occupancy;
mod transactions;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;
use std::path::Path;

use bollard::container::StartContainerResult;
use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum, ContainerUpdateBody, EndpointSettings, Mount, MountPoint, MountType, MountVolumeOptions, RestartPolicy,
    RestartPolicyNameEnum,
};
use futures::future::{self, OptionFuture};
use nonempty_collections::{NEVec, NonEmptyIterator};
use tokio_util::sync::CancellationToken;
use validated::Validated;

pub(crate) use self::occupancy::Occupancy;
use self::occupancy::is_same_storage;
pub(crate) use self::transactions::{Named, Phase, Record, Transaction};
use self::transactions::{Stage, retained_address};
use crate::client::Docker;
use crate::containers::comparison::Difference;
use crate::containers::health::NotReady;
use crate::containers::{ContainerSpec, auto_removes, id_of, is_active, is_running, labels, name_of};
use crate::errors::{Conflict, ConflictOwner, DockerError, all, decode};
use crate::networks::aliased;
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

struct Candidate {
    spec: ContainerSpec,
    body: ContainerCreateBody,
    withheld: Withheld,
    predecessor: Option<ContainerInspectResponse>,
}

#[derive(Default)]
struct Withheld {
    aliases: BTreeMap<String, EndpointSettings>,
    restart_policy: Option<RestartPolicy>,
}

impl Withheld {
    fn take(body: &mut ContainerCreateBody) -> Self {
        let endpoints = body.networking_config.iter_mut().filter_map(|config| config.endpoints_config.as_mut()).flat_map(HashMap::iter_mut);
        let aliases = endpoints.filter_map(|(network, endpoint)| {
            let stated = endpoint.clone();
            endpoint.aliases.take().is_some_and(|aliases| !aliases.is_empty()).then(|| (network.clone(), stated))
        });
        let aliases = aliases.collect();
        let never = RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() };
        Self { aliases, restart_policy: body.host_config.as_mut().and_then(|host| host.restart_policy.replace(never)) }
    }
}

struct Replacement {
    project: Project,
    transaction: Transaction,
    retention: Retention,
    overlaps: bool,
    candidates: Vec<Candidate>,
}

impl Replacement {
    fn new(project: Project, transaction: Transaction, retention: Retention, mut candidates: Vec<Candidate>) -> Result<Self, DockerError> {
        let overlaps = match candidates.as_slice() {
            [Candidate { spec, body, predecessor: Some(held), .. }] => spec.started && Occupancy::from(body).can_run_beside(held),
            _ => false,
        };
        if overlaps {
            candidates.iter_mut().for_each(|candidate| candidate.withheld = Withheld::take(&mut candidate.body));
        }
        let interrupted = candidates.iter().find(|candidate| candidate.predecessor.as_ref().is_some_and(is_active)).filter(|_| retention == Retention::KeepRunning && !overlaps);
        interrupted.map_or(Ok(()), |Candidate { spec, .. }| Err(DockerError::Unretainable { name: spec.name.clone() }))?;
        Ok(Self { project, transaction, retention, overlaps, candidates })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PREPARATION]

impl Docker {
    pub async fn replace(&self, members: NEVec<Member>) -> Result<Vec<String>, NEVec<DockerError>> {
        let (project, name) = (members.first().spec.project.clone(), members.first().spec.name.clone());
        let unsettled = self.transactions(&project).await?.into_iter().find(|transaction| transaction.concerns(&name));
        unsettled.map_or(Ok(()), |earlier| Err(earlier.conflict(ConflictOwner::Replacement)))?;
        let retention = *members.nonempty_iter().map(|member| &member.spec.retention).max();
        let transaction = Transaction::begin(&name, retention);
        let preparing = members.into_iter().enumerate().map(|(position, member)| self.candidate(member, retention, format!("{}.{position}", transaction.id)));
        let candidates = future::join_all(preparing).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
        let replacement = Replacement::new(project, transaction, retention, candidates)?;
        let (docker, abandoned) = (self.clone(), CancellationToken::new());
        let _caller = abandoned.clone().drop_guard();
        self.finishing(Box::pin(async move { docker.perform(&replacement, &abandoned).await })).await
    }

    async fn candidate(&self, Member { spec, predecessor, .. }: Member, retention: Retention, receipt: String) -> Result<Candidate, DockerError> {
        let predecessor = self.predecessor(&spec, predecessor.as_deref(), retention).await?;
        let (mut body, declared) = self.container_body(&spec).await?;
        inherit_storage(&spec, &mut body, &declared, predecessor.as_ref().and_then(|held| held.mounts.as_deref()).unwrap_or_default())?;
        let names = predecessor.as_ref().map(aliased).filter(|names| !names.is_empty()).map(|names| serde_json::to_string(&names)).transpose()?;
        let receipts = [(Label::Replacement, Some(receipt)), (Label::Predecessor, names)].into_iter().filter_map(|(label, value)| Some((label, value?)));
        body.labels.get_or_insert_default().extend(spec.project.namespace.keyed(receipts));
        Ok(Candidate { spec, body, withheld: Withheld::default(), predecessor })
    }

    async fn predecessor(&self, spec: &ContainerSpec, stated: Option<&str>, retention: Retention) -> Result<Option<ContainerInspectResponse>, DockerError> {
        let (current, stated) = future::join(self.container(&spec.name), OptionFuture::from(stated.map(|id| self.container(id)))).await;
        let (current, stated) = (current?, stated.transpose()?.flatten());
        if let Some(foreign) = [&current, &stated].into_iter().flatten().find(|held| !spec.project.shares(labels(held))) {
            return Err(Conflict { name: spec.name.clone(), owner: ConflictOwner::Container(foreign.id.clone()) }.into());
        }
        let is_expected = current.is_none_or(|current| stated.as_ref().is_some_and(|stated| stated.id == current.id));
        is_expected.ok_or_else(|| DockerError::InputChanged { resource: Resource::Container(spec.name.clone()) })?;
        let can_stay = retention == Retention::Remove || !stated.as_ref().is_some_and(|held| auto_removes(held.host_config.as_ref()));
        can_stay.then_some(stated).ok_or_else(|| DockerError::Unretainable { name: spec.name.clone() })
    }
}

fn inherit_storage(spec: &ContainerSpec, body: &mut ContainerCreateBody, declared: &[String], previous: &[MountPoint]) -> Result<(), DockerError> {
    let volumes = previous.iter().filter(|held| held.typ.as_deref() == Some("volume")).filter_map(|held| Some((held.name.as_deref()?, held.destination.as_deref()?, held.rw)));
    let volumes = volumes.collect::<Vec<_>>();
    let mounts = body.host_config.get_or_insert_default().mounts.get_or_insert_default();
    let is_held = |mount: &Mount| mount.typ == Some(MountType::VOLUME) && volumes.iter().any(|(source, ..)| mount.source.as_deref() == Some(source));
    for mount in mounts.iter_mut().filter(|mount| is_held(mount)) {
        mount.volume_options.get_or_insert_default().no_copy = Some(true);
    }
    let stated = mounts.iter().filter_map(|mount| mount.target.clone()).collect::<BTreeSet<_>>();
    let inherited = volumes.iter().filter(|(_, target, _)| !stated.contains(*target) && declared.iter().any(|declared| declared == target));
    mounts.extend(inherited.map(|&(source, target, writable)| Mount {
        typ: Some(MountType::VOLUME),
        source: Some(source.to_owned()),
        target: Some(target.to_owned()),
        read_only: writable.map(|writable| !writable),
        volume_options: Some(MountVolumeOptions { no_copy: Some(true), ..MountVolumeOptions::default() }),
        ..Mount::default()
    }));
    let is_shared = |mount: &&Mount| previous.iter().any(|held| is_same_storage(mount.typ, mount.source.as_deref(), held));
    let shared = mounts.iter().filter(is_shared).filter_map(|mount| mount.target.as_deref()).collect::<Vec<_>>();
    let overwriting = spec.uploads.iter().find(|upload| shared.iter().any(|target| Path::new(&upload.path).starts_with(target)));
    overwriting.map_or(Ok(()), |upload| Err(DockerError::SharedUpload { name: spec.name.clone(), path: upload.path.clone() }))
}

// --- [REPLACEMENT]

impl Docker {
    async fn perform(&self, replacement: &Replacement, abandoned: &CancellationToken) -> Result<Vec<String>, NEVec<DockerError>> {
        let Replacement { project, transaction, retention, .. } = replacement;
        let settle = async |docker: &Self, handover| {
            let performed = docker.transactions(project).await?.into_iter().find(|held| held.id == transaction.id);
            OptionFuture::from(performed.as_ref().map(|performed| docker.settled(project, performed, handover))).await.unwrap_or(Ok(()))
        };
        match self.install(replacement, abandoned).await {
            Ok(installed) if *retention == Retention::Remove => settle(self, Handover::Complete).await.map(|()| installed),
            Ok(installed) => Ok(installed),
            Err(mut failures) => {
                failures.extend(settle(&self.unfenced(), Handover::RollBack).await.err().into_iter().flatten());
                if abandoned.is_cancelled() {
                    let causes = failures.iter().map(|failure| Report::new(failure).to_string()).collect::<Vec<_>>();
                    tracing::warn!(?causes, "went back to the earlier containers, as nobody waits for their replacement");
                }
                Err(failures)
            }
        }
    }

    async fn install(&self, replacement: &Replacement, abandoned: &CancellationToken) -> Result<Vec<String>, NEVec<DockerError>> {
        let Replacement { overlaps, candidates, .. } = replacement;
        let creating = candidates.iter().enumerate().map(|(position, candidate)| self.create_beside(replacement, position, candidate));
        let ids = future::join_all(creating).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
        if *overlaps {
            for (candidate, id) in candidates.iter().zip(&ids) {
                awaited(abandoned, &candidate.spec, self.prove(candidate, id)).await?;
            }
        }
        self.set_aside(replacement).await?;
        if !overlaps {
            for (Candidate { spec, .. }, id) in candidates.iter().zip(&ids) {
                awaited(abandoned, spec, self.start(spec, id)).await?;
            }
        }
        for (Candidate { spec, .. }, id) in candidates.iter().zip(&ids) {
            self.rename(id, &spec.name).await?;
        }
        Ok(ids)
    }

    async fn create_beside(&self, Replacement { project, transaction, .. }: &Replacement, position: usize, Candidate { spec, body, .. }: &Candidate) -> Result<String, DockerError> {
        let id = self.create_named(spec, &transaction.address(project, Stage::Incoming, position, &spec.name), body.clone()).await?;
        for path in spec.uploads.iter().filter(|upload| upload.exclusive).map(|upload| &upload.path) {
            self.file_status(&id, path).await?.is_none().ok_or_else(|| DockerError::Occupied { name: spec.name.clone(), path: path.clone() })?;
        }
        self.upload(&id, &spec.uploads).await?;
        Ok(id)
    }

    async fn prove(&self, Candidate { spec, withheld: Withheld { aliases, restart_policy }, .. }: &Candidate, id: &str) -> Result<(), DockerError> {
        self.start(spec, id).await?;
        if !aliases.is_empty() {
            let started = self.container(id).await?.ok_or_else(|| DockerError::missing(&spec.name))?;
            self.attach_aliases(&started, aliases).await?;
            self.wait_ready(spec, id).await?;
        }
        if restart_policy.is_some() {
            let body = ContainerUpdateBody { restart_policy: restart_policy.clone(), ..ContainerUpdateBody::default() };
            self.api().update_container(id, body).await.map_err(DockerError::operation("update", &spec.name))?;
        }
        Ok(())
    }

    async fn set_aside(&self, Replacement { project, transaction, overlaps, candidates, .. }: &Replacement) -> Result<(), DockerError> {
        for (position, planned) in candidates.iter().enumerate().rev().filter_map(|(position, candidate)| Some((position, candidate.predecessor.as_ref()?))) {
            let (id, name) = (id_of(planned)?, name_of(planned).unwrap_or_default());
            let standing = self.container(id).await?.filter(|held| name_of(held) == Some(name));
            let held = &standing.ok_or_else(|| DockerError::InputChanged { resource: Resource::Container(name.to_owned()) })?;
            if auto_removes(held.host_config.as_ref()) {
                self.stop_and_remove(id).await?;
                continue;
            }
            let stage = if is_active(held) { Stage::Running } else { Stage::Stopped };
            self.rename(id, &transaction.address(project, stage, position, name)).await?;
            if !overlaps {
                self.stop(id).await?;
            }
        }
        Ok(())
    }

    pub async fn start(&self, spec: &ContainerSpec, id: &str) -> Result<(), DockerError> {
        if !spec.started {
            return Ok(());
        }
        let started = self.launch(id).await?;
        match self.wait_ready(spec, id).await {
            Err(failure) if started == StartContainerResult::Started => DockerError::cleaned(Err(failure), self.stop(id).await),
            outcome => outcome,
        }
    }
}

async fn awaited(abandoned: &CancellationToken, spec: &ContainerSpec, starting: impl Future<Output = Result<(), DockerError>>) -> Result<(), DockerError> {
    let started = abandoned.run_until_cancelled(Box::pin(starting)).await;
    started.unwrap_or_else(|| Err(DockerError::NotReady { name: spec.name.clone(), reason: NotReady::Abandoned }))
}

// --- [SETTLEMENT]

impl Docker {
    pub async fn predecessors(&self, project: &Project, installed: &str) -> Result<Vec<String>, DockerError> {
        let transactions = self.transactions(project).await?;
        Ok(transactions.iter().filter(|transaction| transaction.installed(installed)).flat_map(Transaction::predecessors).map(|record| record.id.clone()).collect())
    }

    pub async fn replacements(&self, project: &Project) -> Result<BTreeSet<String>, DockerError> {
        Ok(self.transactions(project).await?.iter().filter(|transaction| transaction.phase() != Phase::Kept).map(|transaction| transaction.name().to_owned()).collect())
    }

    pub async fn settle(&self, project: &Project, installed: &str, handover: Handover) -> Result<(), NEVec<DockerError>> {
        self.settle_each(project, |transaction| transaction.installed(installed), handover).await
    }

    pub async fn withdraw(&self, project: &Project, installed: &str) -> Result<(), NEVec<DockerError>> {
        if self.predecessors(project, installed).await?.is_empty() { Ok(self.stop_and_remove(installed).await?) } else { self.settle(project, installed, Handover::RollBack).await }
    }

    pub async fn recover_replacements(&self, project: &Project, is_selected: impl Fn(&str) -> bool) -> Result<(), NEVec<DockerError>> {
        self.finished().await;
        self.settle_each(project, |transaction| is_selected(transaction.name()), Handover::Resume).await
    }

    pub(super) async fn settle_each(&self, project: &Project, is_concerned: impl Fn(&Transaction) -> bool, handover: Handover) -> Result<(), NEVec<DockerError>> {
        let mut transactions = self.transactions(project).await?;
        transactions.retain(is_concerned);
        if transactions.is_empty() {
            return Ok(());
        }
        let (docker, project) = (self.clone(), project.clone());
        let settling = async move {
            let settled = transactions.iter().map(|transaction| docker.settled(&project, transaction, handover));
            all(future::join_all(settled).await.into_iter().filter_map(Result::err).flatten().collect())
        };
        self.finishing(Box::pin(settling)).await
    }

    async fn settled(&self, project: &Project, transaction: &Transaction, handover: Handover) -> Result<(), NEVec<DockerError>> {
        let direction = match (transaction.phase(), handover) {
            (Phase::Kept, Handover::Resume) => return Ok(()),
            (Phase::Preparing, Handover::Complete | Handover::Archive) | (Phase::Leaving(_), Handover::RollBack) => return Err(transaction.conflict(ConflictOwner::Replacement).into()),
            (Phase::Installed, Handover::Resume) => self.confirmed(project, transaction).await?,
            (Phase::Preparing, Handover::Resume) => Handover::RollBack,
            (Phase::Leaving(asked), Handover::Resume) | (_, asked) => asked,
        };
        match direction {
            Handover::RollBack => self.restore(project, transaction).await,
            forward => Ok(self.finish(project, transaction, forward).await?),
        }
    }

    async fn confirmed(&self, project: &Project, transaction: &Transaction) -> Result<Handover, DockerError> {
        for record in transaction.candidates() {
            let ready = match self.container(&record.id).await? {
                Some(held) if held.state.as_ref().and_then(|state| state.status) == Some(ContainerStateStatusEnum::CREATED) => Ok(()),
                Some(held) => self.wait_ready_as_recorded(project, &held).await,
                None => Err(DockerError::missing(&record.name)),
            };
            match ready {
                Err(failure @ (DockerError::NotReady { .. } | DockerError::Missing { .. })) => {
                    tracing::warn!(name = record.name, error = %Report::new(&failure), "rolling back an interrupted replacement that is no longer ready");
                    return Ok(Handover::RollBack);
                }
                ready => ready?,
            }
        }
        Ok(if transaction.keeps_predecessors() { Handover::Resume } else { Handover::Complete })
    }

    async fn finish(&self, project: &Project, transaction: &Transaction, handover: Handover) -> Result<(), DockerError> {
        for record in transaction.candidates().filter(|record| record.stage.is_some()) {
            self.rename(&record.id, &record.name).await?;
        }
        let Some(leaving) = Stage::leaving(handover) else { return Ok(()) };
        let predecessors = transaction.predecessors().collect::<Vec<_>>();
        let (_, marked) = predecessors.split_last().unzip();
        for Record { id, position, name, .. } in marked.into_iter().flatten().filter(|record| record.stage != Some(leaving)) {
            self.rename(id, &transaction.address(project, leaving, *position, name)).await?;
        }
        let successors = self.successors(transaction).await?;
        let carried = successors.values().flat_map(|held| held.mounts.iter().flatten()).filter_map(|mount| mount.name.clone()).collect::<BTreeSet<_>>();
        for Record { id, position, .. } in predecessors.into_iter().rev() {
            self.drain_and_stop(project, id).await?;
            match handover {
                Handover::Archive => {
                    self.name_again(project, id, successors.get(position)).await?;
                    self.retain(project, id).await?;
                }
                _ => self.stop_and_retire(id, &carried).await?,
            }
        }
        Ok(())
    }

    async fn successors(&self, transaction: &Transaction) -> Result<BTreeMap<usize, ContainerInspectResponse>, DockerError> {
        let reading = transaction.candidates().map(async |record| Ok(self.container(&record.id).await?.map(|held| (record.position, held))));
        future::join_all(reading).await.into_iter().filter_map(Result::transpose).collect()
    }

    async fn name_again(&self, project: &Project, id: &str, successor: Option<&ContainerInspectResponse>) -> Result<(), DockerError> {
        let recorded = successor.and_then(|held| project.namespace.value(labels(held), Label::Predecessor));
        match (recorded, self.container(id).await?) {
            (Some(recorded), Some(held)) => self.attach_aliases(&held, &decode("aliases of a former container", recorded.as_bytes())?).await,
            _ => Ok(()),
        }
    }

    async fn restore(&self, project: &Project, transaction: &Transaction) -> Result<(), NEVec<DockerError>> {
        for Record { id, position, name, .. } in transaction.candidates().filter(|record| record.stage.is_none()) {
            self.rename(id, &transaction.address(project, Stage::Incoming, *position, name)).await?;
        }
        let reading = transaction.predecessors().map(async |record| Ok::<_, DockerError>((record, self.container(&record.id).await?.ok_or_else(|| DockerError::missing(&record.name))?)));
        let previous = future::join_all(reading).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let successors = self.successors(transaction).await?;
        for (record, _) in &previous {
            self.name_again(project, &record.id, successors.get(&record.position)).await?;
        }
        let overlaps = !previous.is_empty() && previous.iter().all(|(_, held)| is_running(held));
        if !overlaps {
            self.remove_candidates(project, transaction, false).await?;
        }
        let mut failures = Vec::new();
        for (record, held) in &previous {
            if self.container(&record.name).await?.is_some() {
                if transaction.keeps_predecessors() {
                    self.retain(project, &record.id).await?
                } else {
                    self.stop_and_retire(&record.id, &BTreeSet::new()).await?
                }
                continue;
            }
            if record.was_running() {
                self.launch(&record.id).await?;
            }
            self.rename(&record.id, &record.name).await?;
            if record.was_running() {
                failures.extend(self.wait_ready_as_recorded(project, held).await.err());
            }
        }
        if overlaps && failures.is_empty() {
            self.remove_candidates(project, transaction, true).await?;
        }
        all(failures)
    }

    async fn remove_candidates(&self, project: &Project, transaction: &Transaction, drains: bool) -> Result<(), DockerError> {
        for record in transaction.candidates().rev() {
            if drains && record.stage.is_none() {
                self.drain_and_stop(project, &record.id).await?;
            }
            self.stop_and_remove(&record.id).await?;
        }
        Ok(())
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
}
