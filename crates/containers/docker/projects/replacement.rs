mod occupancy;
mod transactions;

use core::iter;
use core::mem::DropGuard;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;
use std::path::Path;
use std::sync::nonpoison::Mutex;

use bollard::container::StartContainerResult;
use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum, ContainerUpdateBody, EndpointSettings, Mount, MountPoint, MountType, MountVolumeOptions, RestartPolicy,
    RestartPolicyNameEnum,
};
use futures::FutureExt;
use futures::future::{self, BoxFuture, OptionFuture};
use itertools::Itertools;
use nonempty_collections::{NEVec, NonEmptyIterator};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use validated::Validated;

pub(crate) use self::occupancy::Occupancy;
use self::occupancy::is_same_storage;
pub use self::occupancy::stops_first;
use self::transactions::{Former, Stage, retained_address, staged_address, transaction_id};
pub(crate) use self::transactions::{Named, Phase, Record, Transaction};
use crate::client::Docker;
use crate::containers::comparison::Difference;
use crate::containers::health::NotReady;
use crate::containers::{ContainerSpec, auto_removes, id_of, is_active, is_running, labels, name_of};
use crate::errors::{Conflict, ConflictOwner, DockerError, all};
use crate::networks::aliased;
use crate::projects::plan::Resource;
use crate::projects::{Label, Project};

// --- [VALUES] --------------------------------------------------------------------------

static ORPHANS: Mutex<BTreeMap<String, TaskTracker>> = Mutex::new(BTreeMap::new());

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
    predecessor: Option<ContainerInspectResponse>,
    withheld: Option<Withheld>,
}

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
    transaction: String,
    retention: Retention,
    candidates: Vec<Candidate>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PREPARATION]

impl Docker {
    pub async fn replace(&self, members: NEVec<Member>) -> Result<Vec<String>, NEVec<DockerError>> {
        let (project, name) = (members.first().spec.project.clone(), members.first().spec.name.clone());
        let transactions = self.transactions(&project).await?;
        let unsettled = transactions.iter().find(|transaction| members.iter().any(|member| transaction.concerns(&member.spec.name)));
        unsettled.map_or(Ok(()), |earlier| Err(earlier.conflict(ConflictOwner::Replacement)))?;
        let retention = *members.nonempty_iter().map(|member| &member.spec.retention).max();
        let transaction = transaction_id(&name, retention);
        let preparing = members.into_iter().enumerate().map(|(position, member)| self.candidate(member, format!("{transaction}.{position}")));
        let mut candidates = future::join_all(preparing).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
        if let [Candidate { spec, body, predecessor: Some(held), withheld }] = candidates.as_mut_slice()
            && spec.started
            && Occupancy::from(&*body).can_run_beside(held)
        {
            *withheld = Some(Withheld::take(body));
        }
        let cannot_stay = |Candidate { predecessor, withheld, .. }: &&Candidate| {
            predecessor.as_ref().is_some_and(|held| match retention {
                Retention::Remove => false,
                Retention::Keep => auto_removes(held.host_config.as_ref()),
                Retention::KeepRunning => auto_removes(held.host_config.as_ref()) || withheld.is_none() && is_active(held),
            })
        };
        if let Some(Candidate { spec, .. }) = candidates.iter().find(cannot_stay) {
            return Err(DockerError::Unretainable { name: spec.name.clone() }.into());
        }
        let replacement = Replacement { project: project.clone(), transaction, retention, candidates };
        let (docker, abandoned) = (self.clone(), CancellationToken::new());
        let _caller = abandoned.clone().drop_guard();
        self.finishing_for(&project, Box::pin(async move { docker.perform(&replacement, &abandoned).await })).await
    }

    async fn candidate(&self, Member { spec, predecessor, .. }: Member, receipt: String) -> Result<Candidate, DockerError> {
        let (predecessor, stated) = future::join(self.predecessor(&spec, predecessor.as_deref()), self.container_body(&spec)).await;
        let (predecessor, (body, declared)) = (predecessor?, stated?);
        let mut body = inherit_storage(&spec, body, &declared, predecessor.as_ref().and_then(|held| held.mounts.as_deref()).unwrap_or_default())?;
        let staying = predecessor.as_ref().filter(|held| !auto_removes(held.host_config.as_ref()));
        let former = staying.map(|held| Ok::<_, DockerError>(serde_json::to_string(&Former { id: id_of(held)?.to_owned(), aliases: aliased(held) })?)).transpose()?;
        let receipts = [(Label::Replacement, Some(receipt)), (Label::Predecessor, former)].into_iter().filter_map(|(label, value)| Some((label, value?)));
        body.labels.get_or_insert_default().extend(spec.project.namespace.keyed(receipts));
        Ok(Candidate { spec, body, predecessor, withheld: None })
    }

    async fn predecessor(&self, spec: &ContainerSpec, stated: Option<&str>) -> Result<Option<ContainerInspectResponse>, DockerError> {
        let (current, stated) = future::join(self.container(&spec.name), OptionFuture::from(stated.map(|id| self.container(id)))).await;
        let (current, stated) = (current?, stated.transpose()?.flatten());
        if let Some(foreign) = [&current, &stated].into_iter().flatten().find(|held| !spec.project.shares(labels(held))) {
            return Err(Conflict { name: spec.name.clone(), owner: ConflictOwner::Container(foreign.id.clone()) }.into());
        }
        let is_expected = current.is_none_or(|current| stated.as_ref().is_some_and(|stated| stated.id == current.id));
        is_expected.then_some(stated).ok_or_else(|| DockerError::InputChanged { resource: Resource::Container(spec.name.clone()) })
    }
}

pub(super) fn inherit_storage(spec: &ContainerSpec, mut body: ContainerCreateBody, declared: &[String], previous: &[MountPoint]) -> Result<ContainerCreateBody, DockerError> {
    let volumes = previous.iter().filter(|held| held.typ.as_deref() == Some("volume")).collect::<Vec<_>>();
    let held_at = |target: Option<&str>| volumes.iter().find(|held| held.destination.as_deref().map(Path::new) == target.map(Path::new));
    let earlier = |mount: &Mount| match (mount.typ, &mount.source) {
        (Some(MountType::VOLUME), Some(source)) => volumes.iter().find(|held| held.name.as_ref() == Some(source)),
        (Some(MountType::VOLUME), None) => held_at(mount.target.as_deref()),
        _ => None,
    };
    let host = body.host_config.get_or_insert_default();
    let stated = host.mounts.take().unwrap_or_default();
    let bound = host.binds.iter().flatten().map(|bind| bind.split(':').nth(1).unwrap_or(bind));
    let in_memory = host.tmpfs.iter().flat_map(HashMap::keys).map(String::as_str);
    let taken = stated.iter().filter_map(|mount| mount.target.as_deref()).chain(bound).chain(in_memory).map(Path::new).collect::<BTreeSet<_>>();
    let declared = declared.iter().chain(body.volumes.iter().flatten()).unique_by(|target| Path::new(target.as_str()));
    let open = declared.filter(|target| !taken.contains(Path::new(target.as_str())));
    let added = open.filter_map(|target| match held_at(Some(target)) {
        Some(held) => Some(Mount { typ: Some(MountType::VOLUME), target: Some(target.clone()), read_only: held.rw.map(|is_writable| !is_writable), ..Mount::default() }),
        None => (!spec.is_temporary()).then(|| spec.storage(target)),
    });
    let added = added.collect::<Vec<_>>();
    let mounts = stated.into_iter().chain(added).map(|mount| match earlier(&mount) {
        Some(held) => {
            let options = MountVolumeOptions { no_copy: Some(true), ..mount.volume_options.unwrap_or_default() };
            Mount { source: held.name.clone(), volume_options: Some(options), ..mount }
        }
        None => mount,
    });
    let mounts = host.mounts.insert(mounts.collect());
    let is_shared = |mount: &&Mount| previous.iter().any(|held| is_same_storage(mount, held));
    let shared = mounts.iter().filter(is_shared).filter_map(|mount| mount.target.as_deref()).collect::<Vec<_>>();
    let overwriting = spec.uploads.iter().find(|upload| shared.iter().any(|target| Path::new(&upload.path).starts_with(target)));
    overwriting.map_or(Ok(body), |upload| Err(DockerError::Occupied { name: spec.name.clone(), path: upload.path.clone(), holder: "predecessor" }))
}

// --- [REPLACEMENT]

impl Docker {
    async fn perform(&self, replacement: &Replacement, abandoned: &CancellationToken) -> Result<Vec<String>, NEVec<DockerError>> {
        let Replacement { project, transaction, retention, .. } = replacement;
        let settle = async |docker: &Self, handover| {
            let performed = docker.read_transactions(project).await?.into_iter().find(|held| held.id == *transaction);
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
        let candidates = &replacement.candidates;
        let creating = candidates.iter().enumerate().map(|(position, candidate)| self.create_beside(replacement, position, candidate));
        let ids = future::join_all(creating).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
        for (Candidate { spec, withheld, .. }, id) in iter::zip(candidates, &ids) {
            if let Some(withheld) = withheld {
                awaited(abandoned, spec, self.prove(spec, withheld, id)).await?;
            }
        }
        self.set_aside(replacement).await?;
        for (Candidate { spec, .. }, id) in iter::zip(candidates, &ids).filter(|(candidate, _)| candidate.withheld.is_none()) {
            awaited(abandoned, spec, self.start(spec, id)).await?;
        }
        self.rename_each(iter::zip(candidates, &ids).map(|(candidate, id)| (id.as_str(), candidate.spec.name.clone()))).await?;
        Ok(ids)
    }

    async fn rename_each<'held>(&self, renames: impl Iterator<Item = (&'held str, String)>) -> Result<(), NEVec<DockerError>> {
        let outcomes = future::join_all(renames.map(async |(id, name)| self.rename(id, &name).await)).await;
        all(outcomes.into_iter().filter_map(Result::err).collect())
    }

    async fn create_beside(&self, Replacement { project, transaction, .. }: &Replacement, position: usize, Candidate { spec, body, .. }: &Candidate) -> Result<String, DockerError> {
        let id = self.create_named(spec, &staged_address(project, transaction, Stage::Incoming, position, &spec.name), body.clone()).await?;
        for path in spec.uploads.iter().filter(|upload| upload.exclusive).map(|upload| &upload.path) {
            self.file_status(&id, path).await?.is_none().ok_or_else(|| DockerError::Occupied { name: spec.name.clone(), path: path.clone(), holder: "image" })?;
        }
        self.upload(&id, &spec.uploads).await?;
        Ok(id)
    }

    async fn prove(&self, spec: &ContainerSpec, Withheld { aliases, restart_policy }: &Withheld, id: &str) -> Result<(), DockerError> {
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

    async fn set_aside(&self, Replacement { project, transaction, candidates, .. }: &Replacement) -> Result<(), DockerError> {
        for (position, Candidate { predecessor, withheld, .. }) in candidates.iter().enumerate().rev() {
            match predecessor {
                None => (),
                Some(held) if auto_removes(held.host_config.as_ref()) => self.stop_and_remove(id_of(held)?).await?,
                Some(planned) => {
                    let (id, name) = (id_of(planned)?, name_of(planned).unwrap_or_default());
                    let standing = self.container(id).await?.filter(|held| name_of(held) == Some(name));
                    let held = standing.ok_or_else(|| DockerError::InputChanged { resource: Resource::Container(name.to_owned()) })?;
                    let stage = if is_active(&held) { Stage::Running } else { Stage::Stopped };
                    self.rename(id, &staged_address(project, transaction, stage, position, name)).await?;
                    if withheld.is_none() {
                        self.stop(id).await?;
                    }
                }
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

// --- [ORPHANS]

impl Docker {
    async fn finishing_for<T: Send + 'static>(&self, project: &Project, effect: BoxFuture<'static, Result<T, NEVec<DockerError>>>) -> Result<T, NEVec<DockerError>> {
        let (caller, gone) = oneshot::channel();
        let orphaning = DropGuard::new(caller, |caller| drop(caller.send(project.orphans().token())));
        let done = self.finishing(Box::pin(effect.inspect(move |_| drop(gone)))).await;
        drop(DropGuard::dismiss(orphaning));
        done
    }
}

impl Project {
    fn orphans(&self) -> TaskTracker {
        let closed = || {
            let tracker = TaskTracker::new();
            _ = tracker.close();
            tracker
        };
        ORPHANS.lock().entry(self.container_name("")).or_insert_with(closed).clone()
    }

    pub(crate) async fn orphans_finished(&self) {
        let orphans = ORPHANS.lock().get(&self.container_name("")).cloned();
        OptionFuture::from(orphans.as_ref().map(TaskTracker::wait)).await;
    }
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
        self.settle_each(project, |transaction| transaction.installed(installed).then_some(handover)).await
    }

    pub async fn withdraw(&self, project: &Project, installed: &str) -> Result<(), NEVec<DockerError>> {
        if self.predecessors(project, installed).await?.is_empty() { Ok(self.stop_and_remove(installed).await?) } else { self.settle(project, installed, Handover::RollBack).await }
    }

    pub async fn recover_replacements(&self, project: &Project, is_selected: impl Fn(&str) -> bool) -> Result<(), NEVec<DockerError>> {
        self.finished().await;
        self.settle_each(project, |transaction| is_selected(transaction.name()).then_some(Handover::Resume)).await
    }

    pub(super) async fn settle_each(&self, project: &Project, asked: impl Fn(&Transaction) -> Option<Handover>) -> Result<(), NEVec<DockerError>> {
        let concerned = self.transactions(project).await?.into_iter().filter_map(|transaction| asked(&transaction).map(|handover| (transaction, handover))).collect::<Vec<_>>();
        let (docker, owner) = (self.clone(), project.clone());
        let settling = async move {
            let settled = concerned.iter().map(|(transaction, handover)| docker.settled(&owner, transaction, *handover));
            all(future::join_all(settled).await.into_iter().filter_map(Result::err).flatten().collect())
        };
        self.finishing_for(project, Box::pin(settling)).await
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
            forward => self.finish(project, transaction, forward).await,
        }
    }

    async fn confirmed(&self, project: &Project, transaction: &Transaction) -> Result<Handover, DockerError> {
        let checking = transaction.candidates().map(async |record| match self.container(&record.id).await? {
            Some(held) if held.state.as_ref().and_then(|state| state.status) == Some(ContainerStateStatusEnum::CREATED) => Ok(()),
            Some(held) => self.wait_ready_as_recorded(project, &held).await,
            None => Err(DockerError::missing(&record.name)),
        });
        match future::join_all(checking).await.into_iter().collect::<Result<(), _>>() {
            Ok(()) if transaction.keeps_predecessors() => Ok(Handover::Resume),
            Ok(()) => Ok(Handover::Complete),
            Err(failure @ (DockerError::NotReady { .. } | DockerError::Missing { .. })) => {
                tracing::warn!(name = transaction.name(), error = %Report::new(&failure), "rolling back an interrupted replacement that is no longer ready");
                Ok(Handover::RollBack)
            }
            Err(failure) => Err(failure),
        }
    }

    async fn finish(&self, project: &Project, transaction: &Transaction, handover: Handover) -> Result<(), NEVec<DockerError>> {
        let unnamed = transaction.candidates().filter(|record| record.stage.is_some());
        self.rename_each(unnamed.map(|record| (record.id.as_str(), record.name.clone()))).await?;
        match handover {
            Handover::Resume | Handover::RollBack => (),
            Handover::Archive =>
                for Record { id, .. } in transaction.predecessors().rev() {
                    self.drain_and_stop(project, id).await?;
                    if let Some(aliases) = transaction.aliases(id)
                        && let Some(held) = self.container(id).await?
                    {
                        self.attach_aliases(&held, aliases).await?;
                    }
                    self.rename(id, &retained_address(project, id)).await?;
                },
            Handover::Complete => {
                let successors = future::join_all(transaction.candidates().map(|record| self.container(&record.id))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
                let mounts = successors.iter().flatten().flat_map(|held| held.mounts.iter().flatten());
                let carried = mounts.filter_map(|mount| mount.name.clone()).collect::<BTreeSet<_>>();
                for Record { id, .. } in transaction.predecessors().rev() {
                    self.drain_and_stop(project, id).await?;
                    self.stop_and_retire(id, &carried).await?;
                }
            }
        }
        Ok(())
    }

    async fn restore(&self, project: &Project, transaction: &Transaction) -> Result<(), NEVec<DockerError>> {
        let named = transaction.candidates().filter(|record| record.stage.is_none());
        let incoming = |record: &Record| staged_address(project, &transaction.id, Stage::Incoming, record.position, &record.name);
        self.rename_each(named.map(|record| (record.id.as_str(), incoming(record)))).await?;
        let reading = transaction.predecessors().map(async |record| Ok::<_, DockerError>((record, self.container(&record.id).await?.ok_or_else(|| DockerError::missing(&record.name))?)));
        let previous = future::join_all(reading).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        for (record, held) in &previous {
            if let Some(aliases) = transaction.aliases(&record.id) {
                self.attach_aliases(held, aliases).await?;
            }
        }
        let overlaps = !previous.is_empty() && previous.iter().all(|(_, held)| is_running(held));
        if !overlaps {
            self.remove_candidates(project, transaction, false).await?;
        }
        let mut failures = Vec::new();
        for (record, held) in &previous {
            if self.container(&record.name).await?.is_some() {
                if transaction.keeps_predecessors() { self.retain(project, &record.id).await? } else { self.stop_and_retire(&record.id, &BTreeSet::new()).await? }
                continue;
            }
            let launched = match OptionFuture::from(record.was_running().then(|| self.launch(&record.id))).await.transpose() {
                Err(lost) if lost.status().is_none() => return Err(lost.into()),
                launched => launched,
            };
            self.rename(&record.id, &record.name).await?;
            match launched {
                Ok(None) => (),
                Ok(Some(_)) => failures.extend(self.wait_ready_as_recorded(project, held).await.err()),
                Err(refused) => failures.push(refused),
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
