use core::{iter, mem::DropGuard, num::NonZero};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::{error::Report, path::Path, sync::nonpoison::Mutex};

use bollard::container::StartContainerResult;
use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum, ContainerUpdateBody, EndpointSettings, HostConfig, Mount, MountPoint, MountType, MountVolumeOptions, NetworkingConfig,
    RestartPolicy, RestartPolicyNameEnum,
};
use futures::FutureExt;
use futures::future::{self, BoxFuture, OptionFuture};
use nonempty_collections::{NEVec, NonEmptyIterator};
use tokio::sync::oneshot;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use validated::Validated;

use self::occupancy::is_same_storage;
use self::transactions::{Former, Stage, retained_name, staged_name, transaction_id};
use crate::containers::{ContainerSpec, auto_removes, id_of, is_active, is_running, labels, name_of};
use crate::errors::{Conflict, ConflictOwner, DockerError, combine_failures, decode};
use crate::networks::{aliased, joined};
use crate::projects::plan::Resource;
use crate::projects::{Label, Project};
use crate::{client::Docker, containers::comparison::Difference, containers::files::Upload, containers::health::NotReady};

// --- [MODULES] -------------------------------------------------------------------------

mod occupancy;
mod transactions;

// --- [VALUES] --------------------------------------------------------------------------

static ORPHANS: Mutex<BTreeMap<(String, String), TaskTracker>> = Mutex::new(BTreeMap::new());

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Retention {
    #[default]
    Remove,
    Keep,
    KeepRunning,
}

impl Retention {
    pub(super) fn permits(self, held: &ContainerInspectResponse, overlaps: bool) -> bool {
        match self {
            Self::Keep | Self::KeepRunning if auto_removes(held.host_config.as_ref()) => false,
            Self::Remove | Self::Keep => true,
            Self::KeepRunning => overlaps || !is_active(held),
        }
    }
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
    withheld: Option<DeferredSettings>,
}

struct DeferredSettings {
    aliases: BTreeMap<String, EndpointSettings>,
    restart_policy: Option<RestartPolicy>,
}

impl DeferredSettings {
    fn take(body: &mut ContainerCreateBody) -> Self {
        let endpoints = body.networking_config.iter_mut().filter_map(|config| config.endpoints_config.as_mut()).flat_map(HashMap::iter_mut);
        let aliases = endpoints.filter_map(|(network, endpoint)| {
            let stated = endpoint.clone();
            endpoint.aliases.take().is_some_and(|aliases| !aliases.is_empty()).then(|| (network.clone(), stated))
        });
        let aliases = aliases.collect();
        let never = RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() };
        let stated = body.host_config.as_mut().and_then(|host| host.restart_policy.replace(never));
        Self { aliases, restart_policy: stated.filter(|policy| !matches!(policy.name, None | Some(RestartPolicyNameEnum::NO | RestartPolicyNameEnum::EMPTY))) }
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
        let fixed = members.iter().any(|member| member.spec.fixed_ports);
        let published = members.iter().flat_map(|member| crate::containers::ports::requested(member.spec.body.host_config.as_ref())).filter_map(|port| port.port).collect::<BTreeSet<_>>();
        let available = |failure: &DockerError| matches!(failure, DockerError::PortAllocated { port, .. } if !published.contains(port));
        let attempts = if fixed { 3 } else { 1 };
        for _ in 1..attempts {
            let result = Box::pin(self.replace_once(members.clone())).await;
            match result {
                Err(failures) if failures.iter().all(available) => (),
                result => return result,
            }
        }
        self.replace_once(members).await
    }

    async fn replace_once(&self, members: NEVec<Member>) -> Result<Vec<String>, NEVec<DockerError>> {
        let (project, name) = (members.first().spec.project.clone(), members.first().spec.name.clone());
        let is_concerned = |transaction: &Transaction| members.iter().any(|member| member.spec.names().any(|member_name| transaction.concerns(member_name)));
        if self.settle_each(&project, |transaction| is_concerned(transaction).then_some(Handover::Resume)).await?
            && let Some(kept) = self.transactions(&project).await?.iter().find(|transaction| is_concerned(transaction))
        {
            return Err(kept.conflict(ConflictOwner::Replacement).into());
        }
        let retention = *members.nonempty_iter().map(|member| &member.spec.retention).max();
        let transaction = transaction_id(&name, retention);
        let is_alone = members.len() == NonZero::<usize>::MIN;
        let preparing = members.into_iter().enumerate().map(|(position, member)| self.prepare_candidate(member, is_alone, format!("{transaction}.{position}")));
        let candidates = future::join_all(preparing).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
        let cannot_stay = |candidate: &&Candidate| candidate.predecessor.as_ref().is_some_and(|held| !retention.permits(held, candidate.withheld.is_some()));
        if let Some(Candidate { spec, .. }) = candidates.iter().find(cannot_stay) {
            return Err(DockerError::Unretainable { name: spec.name.clone() }.into());
        }
        let replacement = Replacement { project: project.clone(), transaction, retention, candidates };
        let (docker, abandoned) = (self.clone(), CancellationToken::new());
        let _caller = abandoned.clone().drop_guard();
        self.finishing_for(&project, Box::pin(async move { docker.execute_replacement(&replacement, &abandoned).await })).await
    }

    async fn prepare_candidate(&self, Member { spec, predecessor, .. }: Member, is_alone: bool, receipt: String) -> Result<Candidate, DockerError> {
        let (predecessor, stated) = future::join(self.predecessor(&spec, predecessor.as_deref()), self.container_body(&spec)).await;
        let (predecessor, (body, storage)) = (predecessor?, stated?);
        let mut body = inherit_storage(&spec, body, &storage, predecessor.as_ref().and_then(|held| held.mounts.as_deref()).unwrap_or_default())?;
        let runs_beside = is_alone && spec.started && predecessor.as_ref().is_some_and(|held| Occupancy::from(&body).can_run_beside(held));
        let withheld = runs_beside.then(|| DeferredSettings::take(&mut body));
        let staying = predecessor.as_ref().filter(|held| runs_beside || !ends_when_stopped(held));
        let former = staying.map(|held| Ok::<_, DockerError>(serde_json::to_string(&Former { id: id_of(held)?.to_owned(), aliases: aliased(held) })?)).transpose()?;
        let receipts = [(Label::Replacement, Some(receipt)), (Label::Predecessor, former)].into_iter().filter_map(|(label, value)| Some((label, value?)));
        body.labels.get_or_insert_default().extend(spec.project.namespace.keyed(receipts));
        Ok(Candidate { spec, body, predecessor, withheld })
    }

    async fn predecessor(&self, spec: &ContainerSpec, expected: Option<&str>) -> Result<Option<ContainerInspectResponse>, DockerError> {
        let (current, previous) = future::join(self.container(&spec.name), OptionFuture::from(expected.map(|id| self.container(id)))).await;
        let current = current?;
        let stated = previous
            .transpose()?
            .flatten()
            .map(|held| (held.id.as_deref() == expected).then_some(held).ok_or_else(|| DockerError::InputChanged { resource: Resource::Container(spec.name.clone()) }))
            .transpose()?;
        let owner = [&current, &stated].into_iter().flatten().find_map(|held| spec.project.conflict(labels(held), ConflictOwner::Container(held.id.clone())));
        owner.map_or(Ok(()), |owner| Err(Conflict { name: spec.name.clone(), owner }))?;
        let is_expected = current.is_none_or(|current| stated.as_ref().is_some_and(|stated| stated.id == current.id))
            && stated.as_ref().is_none_or(|held| spec.names().any(|name| name_of(held) == Some(name.as_str())));
        is_expected.then_some(stated).ok_or_else(|| DockerError::InputChanged { resource: Resource::Container(spec.name.clone()) })
    }
}

fn ends_when_stopped(held: &ContainerInspectResponse) -> bool { is_active(held) && auto_removes(held.host_config.as_ref()) }

pub(super) fn inherit_storage(spec: &ContainerSpec, mut body: ContainerCreateBody, storage: &[Mount], previous: &[MountPoint]) -> Result<ContainerCreateBody, DockerError> {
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
    let open = storage.iter().filter(|mount| mount.target.as_deref().is_some_and(|target| !taken.contains(Path::new(target))));
    let added = open.filter_map(|mount| match held_at(mount.target.as_deref()) {
        Some(held) => Some(Mount { source: None, volume_options: None, read_only: held.rw.map(|is_writable| !is_writable), ..mount.clone() }),
        None => mount.source.is_some().then(|| mount.clone()),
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
    async fn execute_replacement(&self, replacement: &Replacement, abandoned: &CancellationToken) -> Result<Vec<String>, NEVec<DockerError>> {
        let Replacement { project, transaction, retention, .. } = replacement;
        let observed = async || self.read_transactions(project).await.map(|transactions| transactions.into_iter().find(|held| held.id == *transaction));
        match self.install(replacement, abandoned).await {
            Ok(installed) if *retention == Retention::Remove => match observed().await? {
                Some(performed) => self.settle_transaction(project, &performed, Handover::Complete).await.map(|()| installed),
                None => Ok(installed),
            },
            Ok(installed) => Ok(installed),
            Err(mut failures) => {
                let undoing = async {
                    match observed().await? {
                        Some(performed) if performed.phase() == Phase::Preparing => self.undo(project, performed).await,
                        Some(performed) => self.settle_transaction(project, &performed, Handover::RollBack).await,
                        None => Ok(()),
                    }
                };
                failures.extend(undoing.await.err().into_iter().flatten());
                if abandoned.is_cancelled() {
                    let causes = failures.iter().map(|failure| Report::new(failure).to_string()).collect::<Vec<_>>();
                    tracing::warn!(?causes, "went back to the earlier containers, as nobody waits for their replacement");
                }
                Err(failures)
            }
        }
    }

    async fn undo(&self, project: &Project, mut performed: Transaction) -> Result<(), NEVec<DockerError>> {
        let naming = performed.predecessors().map(async |Record { id, name, .. }| {
            let is_taken = self.container(name).await?.is_some_and(|held| held.id.as_ref() != Some(id));
            Ok::<_, DockerError>(is_taken.then(|| id.clone()))
        });
        let succeeded = future::join_all(naming).await.into_iter().filter_map(Result::transpose).collect::<Result<BTreeSet<_>, _>>()?;
        performed.records.retain(|record| !succeeded.contains(&record.id));
        self.unfenced().restore(project, &performed).await
    }

    async fn install(&self, replacement: &Replacement, abandoned: &CancellationToken) -> Result<Vec<String>, NEVec<DockerError>> {
        let candidates = &replacement.candidates;
        let creating = candidates.iter().enumerate().map(|(position, candidate)| awaited(abandoned, &candidate.spec, self.create_candidate(replacement, position, candidate)));
        let ids = future::join_all(creating).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
        for (Candidate { spec, withheld, .. }, id) in iter::zip(candidates, &ids) {
            if let Some(withheld) = withheld {
                awaited(abandoned, spec, self.prove(spec, withheld, id)).await?;
            }
        }
        self.stage_predecessors(replacement).await?;
        for (Candidate { spec, .. }, id) in iter::zip(candidates, &ids).filter(|(candidate, _)| candidate.withheld.is_none()) {
            awaited(abandoned, spec, self.start(spec, id)).await?;
        }
        self.rename_each(iter::zip(candidates, &ids).map(|(candidate, id)| (id.as_str(), candidate.spec.name.clone()))).await?;
        Ok(ids)
    }

    async fn rename_each<'held>(&self, renames: impl Iterator<Item = (&'held str, String)>) -> Result<(), NEVec<DockerError>> {
        let outcomes = future::join_all(renames.map(async |(id, name)| self.rename(id, &name).await)).await;
        combine_failures(outcomes.into_iter().filter_map(Result::err).collect())
    }

    async fn create_candidate(&self, Replacement { project, transaction, .. }: &Replacement, position: usize, Candidate { spec, body, .. }: &Candidate) -> Result<String, DockerError> {
        let id = self.create_named(spec, &staged_name(project, transaction, Stage::Incoming, position, &spec.name), body.clone()).await?;
        for path in spec.uploads.iter().filter(|upload| upload.exclusive).map(|upload| &upload.path) {
            self.file_status(&id, path).await?.is_none().ok_or_else(|| DockerError::Occupied { name: spec.name.clone(), path: path.clone(), holder: "image" })?;
        }
        self.upload(&id, &spec.uploads).await?;
        Ok(id)
    }

    async fn prove(&self, spec: &ContainerSpec, DeferredSettings { aliases, restart_policy }: &DeferredSettings, id: &str) -> Result<(), DockerError> {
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

    async fn stage_predecessors(&self, Replacement { project, transaction, candidates, .. }: &Replacement) -> Result<(), DockerError> {
        let replacing = candidates.iter().enumerate().rev().filter_map(|(position, candidate)| Some((position, candidate, candidate.predecessor.as_ref()?)));
        for (position, Candidate { spec, withheld, .. }, planned) in replacing {
            let (id, name) = (id_of(planned)?, name_of(planned).unwrap_or_default());
            let standing = self.container(id).await?;
            if standing.is_none() && ends_when_stopped(planned) {
                continue;
            }
            let held = standing.filter(|held| name_of(held) == Some(name)).ok_or_else(|| DockerError::InputChanged { resource: Resource::Container(name.to_owned()) })?;
            let aside = staged_name(project, transaction, if is_active(&held) { Stage::Running } else { Stage::Stopped }, position, name);
            if withheld.is_none() && ends_when_stopped(&held) {
                let staged = staged_name(project, transaction, Stage::Incoming, candidates.len() + position, name);
                match Box::pin(self.copy(spec, &held, &staged)).await {
                    Err(refused) if matches!(refused.status(), Some(400 | 404)) => {
                        tracing::warn!(name, error = %Report::new(&refused), "no copy of a container that removes itself, so nothing of it is left if its successor fails");
                    }
                    copied => self.rename(&copied?, &aside).await?,
                }
                self.stop_and_remove(id).await?;
            } else {
                match self.rename(id, &aside).await {
                    Err(ended) if ended.status() == Some(404) && ends_when_stopped(&held) => (),
                    renamed => renamed?,
                }
                if withheld.is_none() {
                    self.stop(id).await?;
                }
            }
        }
        Ok(())
    }

    async fn copy(&self, spec: &ContainerSpec, held: &ContainerInspectResponse, name: &str) -> Result<String, DockerError> {
        let (id, config, host) = (id_of(held)?, held.config.clone().unwrap_or_default(), held.host_config.clone().unwrap_or_default());
        let borrows_network = host.network_mode.as_deref().is_some_and(|mode| mode.starts_with("container:"));
        let has_own_name = !borrows_network && host.uts_mode.as_deref() != Some("host") && config.hostname.as_ref().is_some_and(|hostname| !id.starts_with(hostname));
        let body = ContainerCreateBody {
            hostname: config.hostname.clone().filter(|_| has_own_name),
            exposed_ports: config.exposed_ports.clone().filter(|_| !borrows_network),
            entrypoint: Some(config.entrypoint.clone().unwrap_or_default()),
            image: held.image.clone(),
            host_config: Some(HostConfig { binds: host.binds.clone().map(|binds| binds.into_iter().filter(|bind| bind.contains(':')).collect()), ..host.clone() }),
            networking_config: Some(NetworkingConfig { endpoints_config: Some(joined(held).collect()) }),
            ..decode(name, &serde_json::to_vec(&config)?)?
        };
        let previous = held.mounts.as_deref().unwrap_or_default();
        let volumes = previous.iter().filter(|mount| mount.typ.as_deref() == Some("volume"));
        let storage = volumes.map(|mount| Mount { typ: Some(MountType::VOLUME), target: mount.destination.clone(), ..Mount::default() }).collect::<Vec<_>>();
        let body = inherit_storage(&ContainerSpec { uploads: Vec::new(), ..spec.clone() }, body, &storage, previous)?;
        let copy = self.create_named(spec, name, body).await?;
        let is_kept =
            |upload: &&Upload| host.readonly_rootfs == Some(true) || previous.iter().filter_map(|mount| mount.destination.as_deref()).any(|target| Path::new(&upload.path).starts_with(target));
        let uploads = spec.uploads.iter().filter(|upload| !is_kept(upload)).map(|upload| upload.path.as_str());
        match self.copy_files(id, &copy, uploads).await {
            Ok(()) => Ok(copy),
            Err(failure) => DockerError::cleaned(Err(failure), self.stop_and_remove(&copy).await),
        }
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

async fn awaited<T>(abandoned: &CancellationToken, spec: &ContainerSpec, starting: impl Future<Output = Result<T, DockerError>>) -> Result<T, DockerError> {
    let started = abandoned.run_until_cancelled(Box::pin(starting)).await;
    started.unwrap_or_else(|| Err(DockerError::NotReady { name: spec.name.clone(), reason: NotReady::Abandoned }))
}

// --- [ORPHANS]

impl Docker {
    async fn finishing_for<T: Send + 'static>(&self, project: &Project, effect: BoxFuture<'static, Result<T, NEVec<DockerError>>>) -> Result<T, NEVec<DockerError>> {
        let (caller, gone) = oneshot::channel();
        let daemon = self.daemon_id().await?;
        let orphaning = DropGuard::new(caller, |caller| {
            let mut pending = ORPHANS.lock();
            pending.retain(|_, tracker| !tracker.is_empty());
            let tracker = pending.entry((project.container_name(""), daemon.to_owned())).or_default();
            _ = tracker.close();
            drop(caller.send(tracker.token()));
        });
        let done = self.finishing(Box::pin(effect.inspect(move |_| drop(gone)))).await;
        drop(DropGuard::dismiss(orphaning));
        done
    }

    pub(crate) async fn orphans_finished(&self, project: &Project) -> Result<(), DockerError> {
        let name = project.container_name("");
        let pending = ORPHANS.lock().keys().any(|(owner, _)| owner == &name);
        if pending {
            let key = (name, self.daemon_id().await?.to_owned());
            let orphan = ORPHANS.lock().get(&key).cloned();
            if let Some(orphan) = orphan {
                orphan.wait().await;
            }
            ORPHANS.lock().retain(|_, tracker| !tracker.is_empty());
        }
        Ok(())
    }
}

// --- [SETTLEMENT]

impl Docker {
    pub async fn predecessors(&self, project: &Project, installed: &str) -> Result<Vec<String>, DockerError> {
        let transactions = self.transactions(project).await?;
        Ok(transactions.iter().filter(|transaction| transaction.is_installed(installed)).flat_map(Transaction::predecessors).map(|record| record.id.clone()).collect())
    }

    pub async fn replacements(&self, project: &Project) -> Result<BTreeSet<String>, DockerError> {
        Ok(self.transactions(project).await?.iter().filter(|transaction| transaction.phase() != Phase::Kept).map(|transaction| transaction.name().to_owned()).collect())
    }

    pub async fn settle(&self, project: &Project, installed: &str, handover: Handover) -> Result<(), NEVec<DockerError>> {
        self.settle_each(project, |transaction| transaction.is_installed(installed).then_some(handover)).await.map(drop)
    }

    pub async fn withdraw(&self, project: &Project, installed: &str) -> Result<(), NEVec<DockerError>> {
        let is_settled = self.settle_each(project, |transaction| transaction.is_installed(installed).then_some(Handover::RollBack)).await?;
        match OptionFuture::from((!is_settled).then(|| self.container(installed))).await.transpose()?.flatten() {
            Some(held) if project.matches(labels(&held)) && held.id.as_deref() == Some(installed) => Ok(self.stop_and_remove(installed).await?),
            Some(held) => Err(DockerError::from(Conflict { name: installed.to_owned(), owner: ConflictOwner::Container(held.id) }).into()),
            _ => Ok(()),
        }
    }

    pub async fn recover_replacements(&self, project: &Project, is_selected: impl Fn(&str) -> bool) -> Result<(), NEVec<DockerError>> {
        self.finished().await;
        self.settle_each(project, |transaction| is_selected(transaction.name()).then_some(Handover::Resume)).await.map(drop)
    }

    pub(super) async fn settle_each(&self, project: &Project, asked: impl Fn(&Transaction) -> Option<Handover>) -> Result<bool, NEVec<DockerError>> {
        let concerned = self.transactions(project).await?.into_iter().filter_map(|transaction| asked(&transaction).map(|handover| (transaction, handover))).collect::<Vec<_>>();
        if concerned.is_empty() {
            return Ok(false);
        }
        let (docker, owner) = (self.clone(), project.clone());
        let settling = async move {
            let settled = concerned.iter().map(|(transaction, handover)| docker.settle_transaction(&owner, transaction, *handover));
            combine_failures(future::join_all(settled).await.into_iter().filter_map(Result::err).flatten().collect())
        };
        self.finishing_for(project, Box::pin(settling)).await.map(|()| true)
    }

    async fn settle_transaction(&self, project: &Project, transaction: &Transaction, handover: Handover) -> Result<(), NEVec<DockerError>> {
        let direction = match (transaction.phase(), handover) {
            (Phase::Kept, Handover::Resume) => return Ok(()),
            (Phase::Preparing, Handover::Complete | Handover::Archive) | (Phase::Leaving(_), Handover::RollBack) => return Err(transaction.conflict(ConflictOwner::Replacement).into()),
            (Phase::Installed, Handover::Resume) => self.resume_handover(project, transaction).await?,
            (Phase::Preparing, Handover::Resume) => Handover::RollBack,
            (Phase::Leaving(asked), Handover::Resume) | (_, asked) => asked,
        };
        match direction {
            Handover::RollBack => self.restore(project, transaction).await,
            forward => self.finish(project, transaction, forward).await,
        }
    }

    async fn resume_handover(&self, project: &Project, transaction: &Transaction) -> Result<Handover, DockerError> {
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
                    self.rename(id, &retained_name(project, id)).await?;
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
        let incoming = |record: &Record| staged_name(project, &transaction.id, Stage::Incoming, record.position, &record.name);
        self.rename_each(named.map(|record| (record.id.as_str(), incoming(record)))).await?;
        let reading = transaction.predecessors().map(async |record| {
            let (held, holder) = future::join(self.container(&record.id), self.container(&record.name)).await;
            let held = held?.ok_or_else(|| DockerError::missing(&record.name))?;
            if let Some(original) = holder?.filter(|other| other.id != held.id) {
                let copied = auto_removes(held.host_config.as_ref()) && labels(&original) == labels(&held);
                copied.ok_or_else(|| Conflict { name: record.name.clone(), owner: ConflictOwner::Container(original.id.clone()) })?;
                self.stop_and_remove(id_of(&original)?).await?;
            }
            Ok::<_, DockerError>((record, held))
        });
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
            if let Some(holder) = self.container(&record.name).await?.filter(|holder| holder.id.as_ref() != Some(&record.id)) {
                return Err(DockerError::from(Conflict { name: record.name.clone(), owner: ConflictOwner::Container(holder.id) }).into());
            }
            let launched = match OptionFuture::from(record.was_running().then(|| self.launch(&record.id))).await.transpose() {
                Err(lost) if lost.status().is_none() => return Err(lost.into()),
                launched => launched,
            };
            match (launched, self.rename(&record.id, &record.name).await) {
                (Ok(_), Err(lost)) if lost.status() != Some(404) => return Err(lost.into()),
                (Ok(Some(_)), Ok(())) => failures.extend(self.wait_ready_as_recorded(project, held).await.err()),
                (launched, renamed) => failures.extend(launched.err().or(renamed.err())),
            }
        }
        if overlaps && failures.is_empty() {
            self.remove_candidates(project, transaction, true).await?;
        }
        combine_failures(failures)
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
        let address = retained_name(project, id);
        let owned = held.id.as_deref() == Some(id) && project.matches(labels(&held)) && !auto_removes(held.host_config.as_ref());
        owned.ok_or_else(|| Conflict { name: address.clone(), owner: ConflictOwner::Container(held.id.clone()) })?;
        self.stop(id).await?;
        if name_of(&held) == Some(&address) { Ok(()) } else { self.rename(id, &address).await }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::occupancy::Occupancy;
pub use self::occupancy::stops_first;
pub(crate) use self::transactions::{NamedContainer, Phase, Record, Transaction};
