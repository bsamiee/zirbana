use core::{mem::DropGuard, num::NonZero};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::nonpoison::{Mutex, MutexGuard};
use std::{error::Report, path::Path};

use bollard::container::StartContainerResult;
use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum, ContainerUpdateBody, EndpointSettings, HostConfig, Mount, MountPoint, MountType, MountVolumeOptions, NetworkingConfig,
    RestartPolicy, RestartPolicyNameEnum,
};
use futures::future::{self, OptionFuture};
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use nonempty_collections::{NEBTreeMap, NEVec, NonEmptyIterator};
use tokio::sync::oneshot;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use validated::Validated;

use self::occupancy::is_same_storage;
use self::transactions::{Former, Stage, retained_name, staged_name, transaction_id};
use crate::containers::health::ended;
use crate::containers::{ContainerSpec, auto_removes, has_restarted, id_of, is_active, is_running, labels, name_of};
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
    predecessor: Option<ContainerInspectResponse>,
    withheld: Option<DeferredSettings>,
}

struct DeferredSettings {
    aliases: Option<NEBTreeMap<String, EndpointSettings>>,
    restart_policy: Option<RestartPolicy>,
}

impl DeferredSettings {
    fn take(body: &mut ContainerCreateBody) -> Self {
        let endpoints = body.networking_config.iter_mut().filter_map(|config| config.endpoints_config.as_mut()).flat_map(HashMap::iter_mut);
        let aliases = endpoints.filter_map(|(network, endpoint)| {
            let aliases = endpoint.aliases.take().filter(|aliases| !aliases.is_empty())?;
            Some((network.clone(), EndpointSettings { aliases: Some(aliases), ..endpoint.clone() }))
        });
        let aliases = NEBTreeMap::try_from_map(aliases.collect());
        let never = RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() };
        let stated = body.host_config.as_mut().and_then(|host| host.restart_policy.replace(never));
        Self { aliases, restart_policy: stated.filter(|policy| !matches!(policy.name, None | Some(RestartPolicyNameEnum::NO | RestartPolicyNameEnum::EMPTY))) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PREPARATION]

impl Docker {
    pub async fn replace(&self, members: NEVec<Member>) -> Result<Vec<String>, NEVec<DockerError>> {
        let published = || members.iter().flat_map(|member| crate::containers::ports::requested(member.spec.body.host_config.as_ref())).filter_map(|port| port.port);
        let retryable = |failure: &DockerError| matches!(failure, DockerError::PortAllocated { port, .. } if !published().any(|stated| stated == *port));
        let retries = members.iter().find(|member| member.spec.fixed_ports).into_iter().flat_map(|_| 1..3);
        for _ in retries {
            match Box::pin(self.replace_once(members.clone())).await {
                Err(failures) if failures.iter().all(retryable) => (),
                result => return result,
            }
        }
        self.replace_once(members).await
    }

    async fn replace_once(&self, members: NEVec<Member>) -> Result<Vec<String>, NEVec<DockerError>> {
        let project = &members.first().spec.project;
        let is_concerned = |transaction: &Transaction| members.iter().any(|member| member.spec.names().any(|member_name| transaction.concerns(member_name)));
        let resumed = self.settle_each(project, |transaction| is_concerned(transaction).then_some(Handover::Resume)).await?;
        let remaining = OptionFuture::from(resumed.then(|| self.transactions(project))).await.transpose()?;
        remaining.into_iter().flatten().find(is_concerned).map_or(Ok(()), |kept| Err(kept.conflict(ConflictOwner::Replacement)))?;
        let project = project.clone();
        let retention = members.nonempty_iter().map(|member| member.spec.retention).max();
        let transaction = transaction_id(&members.first().spec.name, retention);
        let is_alone = members.len() == NonZero::<usize>::MIN;
        let preparing = members.into_iter().enumerate().map(|(position, member)| self.prepare_candidate(member, is_alone, format!("{transaction}.{position}")));
        let candidates = future::join_all(preparing).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
        candidates.iter().try_for_each(|(candidate, _)| {
            let permitted = candidate.predecessor.as_ref().is_none_or(|held| retention.permits(held, candidate.withheld.is_some()));
            permitted.ok_or_else(|| DockerError::Unretainable { name: candidate.spec.name.clone() })
        })?;
        let (docker, abandoned) = (self.clone(), CancellationToken::new());
        let _caller = abandoned.clone().drop_guard();
        let owner = project.container_name("");
        let effect = async move { docker.execute_replacement(&project, &transaction, retention, candidates, &abandoned).await };
        self.finishing_for(owner, effect).await
    }

    async fn prepare_candidate(&self, Member { spec, predecessor, .. }: Member, is_alone: bool, receipt: String) -> Result<(Candidate, ContainerCreateBody), DockerError> {
        let (predecessor, stated) = future::join(self.predecessor(&spec, predecessor.as_deref()), self.container_body(&spec)).await;
        let (predecessor, (body, storage)) = (predecessor?, stated?);
        let mut body = inherit_storage(&spec, body, &storage, predecessor.as_ref().and_then(|held| held.mounts.as_deref()).unwrap_or_default())?;
        let runs_beside = is_alone && spec.started && predecessor.as_ref().is_some_and(|held| Occupancy::from(&body).can_run_beside(held));
        let withheld = runs_beside.then(|| DeferredSettings::take(&mut body));
        let staying = predecessor.as_ref().filter(|held| runs_beside || !ends_when_stopped(held));
        let former = staying.map(|held| Ok::<_, DockerError>(serde_json::to_string(&Former { id: id_of(held)?.to_owned(), aliases: aliased(held) })?)).transpose()?;
        let receipts = [(Label::Replacement, Some(receipt)), (Label::Predecessor, former)].into_iter().filter_map(|(label, value)| Some((label, value?)));
        body.labels.get_or_insert_default().extend(spec.project.namespace.keyed(receipts));
        Ok((Candidate { spec, predecessor, withheld }, body))
    }

    async fn predecessor(&self, spec: &ContainerSpec, expected: Option<&str>) -> Result<Option<ContainerInspectResponse>, DockerError> {
        let (current, previous) = future::join(self.container(&spec.name), OptionFuture::from(expected.map(|id| self.container(id)))).await;
        let (current, stated) = (current?, previous.transpose()?.flatten());
        let changed = || DockerError::InputChanged { resource: Resource::Container(spec.name.clone()) };
        stated.as_ref().is_none_or(|held| held.id.as_deref() == expected).ok_or_else(changed)?;
        let owner = [&current, &stated].into_iter().flatten().find_map(|held| spec.project.conflict(labels(held), ConflictOwner::Container(held.id.clone())));
        owner.map_or(Ok(()), |owner| Err(Conflict { name: spec.name.clone(), owner }))?;
        let is_expected = current.is_none_or(|current| stated.as_ref().is_some_and(|stated| stated.id == current.id))
            && stated.as_ref().is_none_or(|held| spec.names().any(|name| name_of(held) == Some(name.as_str())));
        is_expected.then_some(stated).ok_or_else(changed)
    }
}

fn ends_when_stopped(held: &ContainerInspectResponse) -> bool { is_active(held) && auto_removes(held.host_config.as_ref()) }

pub(super) fn inherit_storage(spec: &ContainerSpec, mut body: ContainerCreateBody, storage: &[Mount], previous: &[MountPoint]) -> Result<ContainerCreateBody, DockerError> {
    let mounts = inherited_mounts(body.host_config.get_or_insert_default(), storage, previous);
    let shared = mounts.iter().filter(|mount| previous.iter().any(|held| is_same_storage(mount, held))).filter_map(|mount| mount.target.as_deref()).collect::<Vec<_>>();
    let overwriting = spec.uploads.iter().find(|upload| shared.iter().any(|target| Path::new(&upload.path).starts_with(target)));
    overwriting.map_or(Ok(body), |upload| Err(DockerError::Occupied { name: spec.name.clone(), path: upload.path.clone(), holder: "predecessor" }))
}

fn inherited_mounts<'host>(host: &'host mut HostConfig, storage: &[Mount], previous: &[MountPoint]) -> &'host [Mount] {
    let volumes = previous.iter().filter(|held| held.typ.as_deref() == Some("volume"));
    let held_at = |target: Option<&str>| volumes.clone().find(|held| held.destination.as_deref().map(Path::new) == target.map(Path::new));
    let earlier = |mount: &Mount| match (mount.typ, &mount.source) {
        (Some(MountType::VOLUME), Some(source)) => volumes.clone().find(|held| held.name.as_ref() == Some(source)),
        (Some(MountType::VOLUME), None) => held_at(mount.target.as_deref()),
        _ => None,
    };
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
    host.mounts.insert(mounts.collect())
}

// --- [REPLACEMENT]

impl Docker {
    async fn execute_replacement(
        &self,
        project: &Project,
        transaction: &str,
        retention: Retention,
        candidates: Vec<(Candidate, ContainerCreateBody)>,
        abandoned: &CancellationToken,
    ) -> Result<Vec<String>, NEVec<DockerError>> {
        let observed = async || self.read_transactions(project).await.map(|transactions| transactions.into_iter().find(|held| held.id == transaction));
        match self.install(project, transaction, candidates, abandoned).await {
            Ok(installed) if retention == Retention::Remove => match observed().await? {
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

    async fn install(&self, project: &Project, transaction: &str, candidates: Vec<(Candidate, ContainerCreateBody)>, abandoned: &CancellationToken) -> Result<Vec<String>, NEVec<DockerError>> {
        let creating = candidates.into_iter().enumerate().map(async |(position, (candidate, body))| {
            let spec = &candidate.spec;
            (!abandoned.is_cancelled()).ok_or_else(|| cancelled(spec))?;
            let staged = staged_name(project, transaction, Stage::Incoming, position, &spec.name);
            let id = Box::pin(self.create_named(spec, &staged, body)).await?;
            awaited(abandoned, spec, self.upload_candidate(spec, &id)).await?;
            Ok::<_, DockerError>((candidate, id))
        });
        let created = future::join_all(creating).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
        let waiting: &[_] = match created.as_slice() {
            [(Candidate { spec, withheld: Some(withheld), .. }, id)] => {
                awaited(abandoned, spec, self.prove(spec, withheld, id)).await?;
                &[]
            }
            ordered => ordered,
        };
        self.stage_predecessors(project, transaction, &created).await?;
        stream::iter(waiting).then(|(candidate, id)| awaited(abandoned, &candidate.spec, self.start(&candidate.spec, id))).try_collect::<()>().await?;
        self.rename_each(created.iter().map(|(candidate, id)| (id.as_str(), &candidate.spec.name))).await?;
        Ok(created.into_iter().map(|(_, id)| id).collect())
    }

    async fn rename_each<'held>(&self, renames: impl Iterator<Item = (&'held str, impl AsRef<str>)>) -> Result<(), NEVec<DockerError>> {
        let outcomes = future::join_all(renames.map(async |(id, name)| self.rename(id, name.as_ref()).await)).await;
        combine_failures(outcomes.into_iter().filter_map(Result::err).collect())
    }

    async fn upload_candidate(&self, spec: &ContainerSpec, id: &str) -> Result<(), DockerError> {
        let exclusive = spec.uploads.iter().filter(|upload| upload.exclusive);
        stream::iter(exclusive)
            .then(async |upload| self.file_status(id, &upload.path).await?.is_none().ok_or_else(|| DockerError::Occupied { name: spec.name.clone(), path: upload.path.clone(), holder: "image" }))
            .try_collect::<()>()
            .await?;
        self.upload(id, &spec.uploads).await
    }

    async fn prove(&self, spec: &ContainerSpec, DeferredSettings { aliases, restart_policy }: &DeferredSettings, id: &str) -> Result<(), DockerError> {
        self.start(spec, id).await?;
        let attaching = aliases.as_ref().map(async |networks| {
            let started = self.container(id).await?.ok_or_else(|| DockerError::missing(&spec.name))?;
            self.attach_aliases(&started, networks.as_ref()).await?;
            self.wait_ready(spec, id).await
        });
        OptionFuture::from(attaching).await.transpose()?;
        let enabling = restart_policy.as_ref().map(|policy| {
            let body = ContainerUpdateBody { restart_policy: Some(policy.clone()), ..ContainerUpdateBody::default() };
            self.api().update_container(id, body)
        });
        OptionFuture::from(enabling).await.transpose().map_err(DockerError::operation("update", &spec.name))?;
        let reason = match self.container(id).await? {
            Some(held) if !is_running(&held) => ended(&held),
            Some(held) if !has_restarted(&held)? => return Ok(()),
            Some(_) | None => NotReady::Exited,
        };
        Err(DockerError::NotReady { name: spec.name.clone(), reason })
    }

    async fn stage_predecessors(&self, project: &Project, transaction: &str, candidates: &[(Candidate, String)]) -> Result<(), DockerError> {
        let replacing = candidates.iter().enumerate().rev().filter_map(|(position, (candidate, _))| Some((position, candidate, candidate.predecessor.as_ref()?)));
        for (position, Candidate { spec, withheld, .. }, planned) in replacing {
            let (id, name) = (id_of(planned)?, name_of(planned).unwrap_or_default());
            let standing = self.container(id).await?;
            let (held, stage) = match standing.as_ref().filter(|held| name_of(held) == Some(name)) {
                Some(held) if is_active(held) => (held, Stage::Running),
                Some(held) => (held, Stage::Stopped),
                None if standing.is_none() && ends_when_stopped(planned) => continue,
                None => return Err(DockerError::InputChanged { resource: Resource::Container(name.to_owned()) }),
            };
            let aside = staged_name(project, transaction, stage, position, name);
            match withheld {
                None if ends_when_stopped(held) => {
                    let staged = staged_name(project, transaction, Stage::Incoming, candidates.len() + position, name);
                    match Box::pin(self.copy(spec, held, &staged)).await {
                        Err(refused) if matches!(refused.status(), Some(400 | 404)) => {
                            tracing::warn!(name, error = %Report::new(&refused), "no copy of a container that removes itself, so nothing of it is left if its successor fails");
                        }
                        copied => self.rename(&copied?, &aside).await?,
                    }
                    self.stop_and_remove(id).await?;
                }
                None => {
                    self.rename(id, &aside).await?;
                    self.stop(id).await?;
                }
                Some(_) => match self.rename(id, &aside).await {
                    Err(ended) if ended.status() == Some(404) && ends_when_stopped(held) => (),
                    renamed => renamed?,
                },
            }
        }
        Ok(())
    }

    async fn copy(&self, spec: &ContainerSpec, held: &ContainerInspectResponse, name: &str) -> Result<String, DockerError> {
        let (id, config, host) = (id_of(held)?, held.config.clone().unwrap_or_default(), held.host_config.clone().unwrap_or_default());
        let borrows_network = host.network_mode.as_deref().is_some_and(|mode| mode.starts_with("container:"));
        let defaults = decode(name, &serde_json::to_vec(&config)?)?;
        let read_only = host.readonly_rootfs == Some(true);
        let previous = held.mounts.as_deref().unwrap_or_default();
        let volumes = previous.iter().filter(|mount| mount.typ.as_deref() == Some("volume"));
        let storage = volumes.map(|mount| Mount { typ: Some(MountType::VOLUME), target: mount.destination.clone(), ..Mount::default() }).collect::<Vec<_>>();
        let mut host = HostConfig { binds: host.binds.map(|binds| binds.into_iter().filter(|bind| bind.contains(':')).collect()), ..host };
        inherited_mounts(&mut host, &storage, previous);
        let body = ContainerCreateBody {
            hostname: config.hostname.filter(|hostname| !borrows_network && host.uts_mode.as_deref() != Some("host") && !id.starts_with(hostname)),
            exposed_ports: config.exposed_ports.filter(|_| !borrows_network),
            entrypoint: Some(config.entrypoint.unwrap_or_default()),
            image: held.image.clone(),
            host_config: Some(host),
            networking_config: Some(NetworkingConfig { endpoints_config: Some(joined(held).collect()) }),
            ..defaults
        };
        let copy = self.create_named(spec, name, body).await?;
        let is_kept = |upload: &&Upload| read_only || previous.iter().filter_map(|mount| mount.destination.as_deref()).any(|target| Path::new(&upload.path).starts_with(target));
        let uploads = spec.uploads.iter().filter(|upload| !is_kept(upload)).map(|upload| upload.path.as_str());
        match self.copy_files(id, &copy, uploads).await {
            Ok(()) => Ok(copy),
            Err(failure) => DockerError::cleaned(Err(failure), self.stop_and_remove(&copy).await),
        }
    }

    pub async fn start(&self, spec: &ContainerSpec, id: &str) -> Result<(), DockerError> {
        let starting = spec.started.then(async || {
            let started = self.launch(id).await?;
            match self.wait_ready(spec, id).await {
                Err(failure) if started == StartContainerResult::Started => DockerError::cleaned(Err(failure), self.stop(id).await),
                outcome => outcome,
            }
        });
        OptionFuture::from(starting).await.unwrap_or(Ok(()))
    }
}

fn cancelled(spec: &ContainerSpec) -> DockerError { DockerError::NotReady { name: spec.name.clone(), reason: NotReady::Abandoned } }

async fn awaited(abandoned: &CancellationToken, spec: &ContainerSpec, starting: impl Future<Output = Result<(), DockerError>>) -> Result<(), DockerError> {
    abandoned.run_until_cancelled(Box::pin(starting)).await.unwrap_or_else(|| Err(cancelled(spec)))
}

// --- [ORPHANS]

fn pending_orphans() -> MutexGuard<'static, BTreeMap<(String, String), TaskTracker>> {
    let mut pending = ORPHANS.lock();
    pending.retain(|_, tracker| !tracker.is_empty());
    pending
}

impl Docker {
    fn finishing_for<T: Send + 'static>(&self, owner: String, effect: impl Future<Output = Result<T, NEVec<DockerError>>> + Send + 'static) -> impl Future<Output = Result<T, NEVec<DockerError>>> {
        let (caller, gone) = oneshot::channel();
        let finishing = self.finishing(Box::pin(effect.inspect(move |_| drop(gone))));
        async move {
            let daemon = self.daemon_id().await?;
            let orphaning = DropGuard::new(caller, |caller| {
                let mut pending = pending_orphans();
                let tracker = pending.entry((owner, daemon.to_owned())).or_default();
                _ = tracker.close();
                drop(caller.send(tracker.token()));
            });
            let done = finishing.await;
            drop(DropGuard::dismiss(orphaning));
            done
        }
    }

    pub(crate) async fn orphans_finished(&self, project: &Project) -> Result<(), DockerError> {
        let name = project.container_name("");
        let pending = pending_orphans().keys().any(|(owner, _)| owner == &name);
        let daemon = OptionFuture::from(pending.then(|| self.daemon_id())).await.transpose()?;
        let orphan = daemon.and_then(|daemon| ORPHANS.lock().get(&(name, daemon.to_owned())).cloned());
        OptionFuture::from(orphan.as_ref().map(TaskTracker::wait)).await.unwrap_or_default();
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
        let concerned = self.transactions(project).await?.into_iter().filter_map(|transaction| asked(&transaction).map(|handover| (transaction, handover)));
        let Some(concerned) = NEVec::try_from_vec(concerned.collect()) else { return Ok(false) };
        let (docker, owner) = (self.clone(), project.clone());
        let settling = async move {
            let settled = concerned.iter().map(|(transaction, handover)| docker.settle_transaction(&owner, transaction, *handover));
            combine_failures(future::join_all(settled).await.into_iter().filter_map(Result::err).flatten().collect())
        };
        self.finishing_for(project.container_name(""), settling).await.map(|()| true)
    }

    async fn settle_transaction(&self, project: &Project, transaction: &Transaction, handover: Handover) -> Result<(), NEVec<DockerError>> {
        let direction = match (transaction.phase(), handover) {
            (Phase::Kept, Handover::Resume) => return Ok(()),
            (Phase::Preparing, Handover::Complete | Handover::Archive) | (Phase::Leaving(_), Handover::RollBack) => return Err(transaction.conflict(ConflictOwner::Replacement).into()),
            (Phase::Installed, Handover::Resume) => self.resume_handover(project, transaction).await?,
            (Phase::Preparing, Handover::Resume) => Handover::RollBack,
            (Phase::Leaving(asked), Handover::Resume) | (_, asked) => asked,
        };
        let unnamed = transaction.candidates().filter(|record| record.stage.is_some());
        let naming = self.rename_each(unnamed.map(|record| (record.id.as_str(), &record.name)));
        let carrying = match direction {
            Handover::RollBack => return self.restore(project, transaction).await,
            Handover::Resume => return naming.await,
            Handover::Archive => None,
            Handover::Complete => Some(async {
                let successors = future::join_all(transaction.candidates().map(|record| self.container(&record.id))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
                let mounts = successors.into_iter().flatten().flat_map(|held| held.mounts.into_iter().flatten());
                Ok::<_, DockerError>(mounts.filter_map(|mount| mount.name).collect::<BTreeSet<_>>())
            }),
        };
        naming.await?;
        let carried = OptionFuture::from(carrying).await.transpose()?;
        for Record { id, .. } in transaction.predecessors().rev() {
            self.drain_and_stop(project, id).await?;
            match &carried {
                Some(volumes) => self.stop_and_retire(id, volumes).await?,
                None => {
                    let restoring = transaction.aliases(id).map(async |aliases| {
                        let held = self.container(id).await?;
                        OptionFuture::from(held.as_ref().map(|held| self.attach_aliases(held, aliases))).await.unwrap_or(Ok(()))
                    });
                    OptionFuture::from(restoring).await.transpose()?;
                    self.rename(id, &retained_name(project, id)).await?;
                }
            }
        }
        Ok(())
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

    async fn restore(&self, project: &Project, transaction: &Transaction) -> Result<(), NEVec<DockerError>> {
        let named = transaction.candidates().filter(|record| record.stage.is_none());
        let incoming = |record: &Record| staged_name(project, &transaction.id, Stage::Incoming, record.position, &record.name);
        self.rename_each(named.map(|record| (record.id.as_str(), incoming(record)))).await?;
        let reading = transaction.predecessors().map(async |record| {
            let (held, holder) = future::join(self.container(&record.id), self.container(&record.name)).await;
            let held = held?.ok_or_else(|| DockerError::missing(&record.name))?;
            let removing = holder?.filter(|other| other.id != held.id).map(async |original| {
                let copied = auto_removes(held.host_config.as_ref()) && labels(&original) == labels(&held);
                copied.ok_or_else(|| Conflict { name: record.name.clone(), owner: ConflictOwner::Container(original.id.clone()) })?;
                self.stop_and_remove(id_of(&original)?).await
            });
            OptionFuture::from(removing).await.transpose()?;
            Ok::<_, DockerError>((record, held))
        });
        let previous = future::join_all(reading).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let aliases = previous.iter().filter_map(|(record, held)| Some((held, transaction.aliases(&record.id)?)));
        stream::iter(aliases).then(|(held, aliases)| self.attach_aliases(held, aliases)).try_collect::<()>().await?;
        let restoring = stream::iter(&previous).map(Ok::<_, DockerError>).try_filter_map(async |(record, held)| {
            let holder = self.container(&record.name).await?.filter(|holder| holder.id.as_ref() != Some(&record.id));
            holder.map_or(Ok(()), |holder| Err(Conflict { name: record.name.clone(), owner: ConflictOwner::Container(holder.id) }))?;
            let launched = match OptionFuture::from(record.was_running().then(|| self.launch(&record.id))).await.transpose() {
                Err(lost) if lost.status().is_none() => return Err(lost),
                launched => launched,
            };
            match (launched, self.rename(&record.id, &record.name).await) {
                (Ok(_), Err(lost)) if lost.status() != Some(404) => Err(lost),
                (Ok(Some(_)), Ok(())) => Ok(self.wait_ready_as_recorded(project, held).await.err()),
                (launched, renamed) => Ok(launched.err().or(renamed.err())),
            }
        });
        let failures = Box::pin(restoring.try_collect());
        let restored = async { combine_failures(failures.await?) };
        match previous.as_slice() {
            [_, ..] if previous.iter().all(|(_, held)| is_running(held)) => {
                restored.await?;
                Ok(self.remove_candidates(transaction, Some(project)).await?)
            }
            _ => {
                self.remove_candidates(transaction, None).await?;
                restored.await
            }
        }
    }

    async fn remove_candidates(&self, transaction: &Transaction, drain: Option<&Project>) -> Result<(), DockerError> {
        stream::iter(transaction.candidates().rev())
            .then(async |record| {
                let draining = drain.filter(|_| record.stage.is_none()).map(|project| self.drain_and_stop(project, &record.id));
                OptionFuture::from(draining).await.transpose()?;
                self.stop_and_remove(&record.id).await
            })
            .try_collect()
            .await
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
        OptionFuture::from((name_of(&held) != Some(&address)).then(|| self.rename(id, &address))).await.unwrap_or(Ok(()))
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::occupancy::Occupancy;
pub use self::occupancy::stops_first;
pub(crate) use self::transactions::{NamedContainer, Phase, Record, Transaction};
