use core::{convert::identity, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;

use backon::{ConstantBuilder, Retryable};
use bollard::container::StartContainerResult;
use bollard::models::{ContainerCreateBody, ContainerUpdateBody, EndpointSettings, PortBinding, RestartPolicy, RestartPolicyNameEnum};
use futures::future::{self, BoxFuture, OptionFuture};
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeMap, NEVec, NonEmptyIterator};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use validated::Validated;

use super::records::{Former, Receipt, Role, aside_name, transaction_id};
use super::storage::{copied, inherit_storage};
use super::{Handover, Member, Replacement, Stage, joined, raised};
use crate::client::Docker;
use crate::containers::health::{Probe, Prober, Returned};
use crate::containers::{Container, specification::ContainerSpec, succession::Order};
use crate::errors::{DockerError, NotReady};
use crate::networks::aliased;
use crate::ownership::{Conflict, ConflictOwner, Label, Project, Resource};
use crate::ports::requested;

// --- [TYPES] ---------------------------------------------------------------------------

struct Candidate {
    spec: ContainerSpec,
    body: ContainerCreateBody,
    predecessor: Option<Container>,
    deferred: Option<DeferredSettings>,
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
        let aliases = NEBTreeMap::try_from_map(aliases.collect::<BTreeMap<_, _>>());
        let never = RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() };
        let stated = body.host_config.as_mut().and_then(|host| host.restart_policy.replace(never));
        Self { aliases, restart_policy: stated.filter(|policy| !matches!(policy.name, None | Some(RestartPolicyNameEnum::NO | RestartPolicyNameEnum::EMPTY))) }
    }
}

struct Question {
    stopping: Vec<Container>,
    answer: oneshot::Sender<()>,
}

struct Caller {
    gone: CancellationToken,
    asking: oneshot::Sender<Question>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ORDER]

impl ContainerSpec {
    pub(in crate::projects) fn order_after(&self, predecessor: Option<&Container>, body: &ContainerCreateBody, is_alone: bool, keeps_predecessor: bool) -> Result<Option<Order>, DockerError> {
        let order = predecessor.and_then(|current| Order::between(current, body)).map(|order| match self.order {
            Some(Order::StartFirst) | None if is_alone && self.started => order,
            Some(Order::StartFirst | Order::StopFirst) | None => Order::StopFirst,
        });
        let is_admitted = !(keeps_predecessor && predecessor.is_some_and(Container::removes_itself)) && (self.order, order) != (Some(Order::StartFirst), Some(Order::StopFirst));
        is_admitted.then_some(order).ok_or_else(|| DockerError::Unretainable { name: self.name.clone() })
    }
}

// --- [PREPARATION]

impl Docker {
    pub(in crate::projects) async fn replace<E: From<DockerError>>(&self, members: NEVec<Member>, before_stop: &impl AsyncFn(&[Container]) -> Result<(), E>) -> Result<Vec<String>, NEVec<E>> {
        match members.as_ref().as_slice() {
            [Member { spec, predecessor: None, .. }]
                if spec.uploads.is_empty() && spec.revision.is_none() && !spec.keeps_predecessor && requested(spec.body.host_config.as_ref()).all(|published| published.port.is_some()) =>
                self.install_first(spec).await.map(|id| vec![id]).map_err(|failure| NEVec::new(failure.into())),
            replacing => {
                let is_lost = |failure: &DockerError| matches!(failure, DockerError::PortAllocated { port, .. } if !replacing.iter().any(|member| member.spec.states_port(*port)));
                let attempts = ConstantBuilder::default().with_delay(Duration::ZERO).with_max_times(2);
                let attempt = || Box::pin(self.replace_once(members.clone(), before_stop));
                let replaced = attempt.retry(attempts).when(|failure| failure.as_ref().left().is_some_and(|failures| failures.iter().all(is_lost))).await;
                replaced.map_err(|failure| failure.either(raised, identity))
            }
        }
    }

    async fn install_first(&self, spec: &ContainerSpec) -> Result<String, DockerError> {
        let (body, storage) = self.container_body(spec).await?;
        let id = self.create_named(&spec.project, &spec.volumes().collect(), &spec.name, inherit_storage(spec, body, &storage, &[], &[])?).await?;
        match self.start(spec, &id).await {
            Ok(()) => Ok(id),
            Err(failure) => DockerError::cleaned(Err(failure), self.stop_and_remove(&id).await),
        }
    }

    async fn replace_once<E: From<DockerError>>(&self, members: NEVec<Member>, before_stop: &impl AsyncFn(&[Container]) -> Result<(), E>) -> Result<Vec<String>, Either<NEVec<DockerError>, NEVec<E>>> {
        let (project, transaction) = (members.first().spec.project.clone(), transaction_id(&members.first().spec.name));
        let keeps_predecessor = members.iter().any(|member| member.spec.keeps_predecessor);
        let candidates = self.prepare(&project, &transaction, members, keeps_predecessor).await.map_err(Either::Left)?;

        let (gone, (asking, questions)) = (CancellationToken::new(), oneshot::channel());
        let _present = gone.clone().drop_guard();
        let (docker, caller) = (self.clone(), Caller { gone, asking });
        let replacing = self.finishing(Box::pin(async move { docker.exchange(&project, &transaction, candidates, caller, keeps_predecessor).await }));
        let answering = async {
            let Question { stopping, answer } = questions.await.ok()?;
            match before_stop(&stopping).await {
                Ok(()) => {
                    _ = answer.send(());
                    None
                }
                Err(refusal) => Some(refusal),
            }
        };
        match future::join(replacing, answering).await {
            (replaced, None) => replaced.map_err(Either::Left),
            (replaced, Some(refusal)) => {
                let failures = replaced.err().into_iter().flatten().filter(|failure| !matches!(failure, DockerError::NotReady { reason: NotReady::Abandoned, .. }));
                let mut refused = NEVec::new(refusal);
                refused.extend(failures.map(E::from));
                Err(Either::Right(refused))
            }
        }
    }

    async fn prepare(&self, project: &Project, transaction: &str, members: NEVec<Member>, keeps_predecessor: bool) -> Result<Vec<Candidate>, NEVec<DockerError>> {
        let is_concerned = |replacement: &Replacement| members.iter().any(|member| member.spec.names().any(|name| replacement.concerns(name)));
        let unfinished = async || Ok::<_, DockerError>(self.replacements_of(project).await?.into_iter().filter(is_concerned).collect::<Vec<_>>());
        match unfinished().await? {
            settled if settled.is_empty() => (),
            interrupted => {
                self.recover_each(project, interrupted).await?;
                unfinished().await?.first().map_or(Ok(()), |kept| Err(kept.conflict(ConflictOwner::Replacement)))?;
            }
        }
        let is_alone = members.len() == NonZero::<usize>::MIN;
        let preparing = members.into_iter().enumerate().map(|(position, member)| {
            let receipt = Receipt { transaction: transaction.to_owned(), position, keeps_predecessor, predecessor: None, renews: Vec::new() };
            self.prepare_candidate(member, is_alone, receipt)
        });
        future::join_all(preparing).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()
    }

    async fn prepare_candidate(&self, Member { spec, predecessor, .. }: Member, is_alone: bool, receipt: Receipt) -> Result<Candidate, DockerError> {
        let (predecessor, requested) = future::join(self.predecessor(&spec, predecessor.as_deref()), self.container_body(&spec)).await;
        let (predecessor, (body, storage)) = (predecessor?, requested?);
        let mounted = predecessor.as_ref().and_then(|predecessor| predecessor.inspection.mounts.as_deref()).unwrap_or_default();
        let archived = match (&spec.revision, mounted) {
            (Some(revision), [_, ..]) => revision.files().await?,
            (Some(_) | None, _) => Vec::new(),
        };
        let mut body = inherit_storage(&spec, body, &storage, mounted, &archived)?;
        let order = spec.order_after(predecessor.as_ref(), &body, is_alone, receipt.keeps_predecessor)?;
        let deferred = (order == Some(Order::StartFirst)).then(|| DeferredSettings::take(&mut body));
        let former = predecessor.as_ref().map(|predecessor| Former { id: predecessor.id.clone(), aliases: aliased(predecessor) });
        let receipt = serde_json::to_string(&Receipt { predecessor: former, ..receipt })?;
        body.labels.get_or_insert_default().extend(spec.project.namespace.keyed([(Label::Replacement, receipt)]));
        Ok(Candidate { spec, body, predecessor, deferred })
    }

    async fn predecessor(&self, spec: &ContainerSpec, expected: Option<&str>) -> Result<Option<Container>, DockerError> {
        let (current, planned) = future::join(self.container(&spec.name), OptionFuture::from(expected.map(|id| self.container(id)))).await;
        let (current, planned) = (current?, planned.transpose()?.flatten());
        let owner = [&current, &planned].into_iter().flatten().find_map(|container| spec.project.conflict(container.labels(), ConflictOwner::Container(Some(container.id.clone()))));
        owner.map_or(Ok(()), |owner| Err(Conflict { name: spec.name.clone(), owner }))?;
        let is_expected = current.is_none_or(|current| planned.as_ref().is_some_and(|planned| planned.id == current.id))
            && planned.as_ref().is_none_or(|planned| Some(planned.id.as_str()) == expected && spec.names().any(|name| *name == planned.name));
        is_expected.then_some(planned).ok_or_else(|| DockerError::InputChanged { resource: Resource::Container(spec.name.clone()) })
    }
}

fn ends_when_stopped(container: &Container) -> bool { container.is_active() && container.removes_itself() }

// --- [EXCHANGE]

impl Docker {
    async fn exchange(&self, project: &Project, transaction: &str, candidates: Vec<Candidate>, caller: Caller, keeps_predecessor: bool) -> Result<Vec<String>, NEVec<DockerError>> {
        let gone = caller.gone.clone();
        match self.install(project, transaction, candidates, caller).boxed().await {
            Ok(ids) if keeps_predecessor => Ok(ids),
            Ok(ids) => self.settle_own(project, transaction, Handover::Complete).boxed().await.map(|()| ids),
            Err(failures) => {
                let failures = joined(failures, self.settle_own(project, transaction, Handover::RollBack).boxed().await);
                if gone.is_cancelled() {
                    let causes = failures.iter().map(|failure| Report::new(failure).to_string()).collect::<Vec<_>>();
                    tracing::warn!(?causes, "went back to the earlier containers, as nobody waits for their replacement");
                }
                Err(failures)
            }
        }
    }

    async fn install(&self, project: &Project, transaction: &str, candidates: Vec<Candidate>, caller: Caller) -> Result<Vec<String>, NEVec<DockerError>> {
        let Caller { gone, .. } = &caller;
        let creating = candidates.into_iter().enumerate().map(async |(position, candidate)| {
            let spec = &candidate.spec;
            (!gone.is_cancelled()).ok_or_else(|| abandoned(spec))?;
            let incoming = aside_name(project, transaction, Role::Incoming, position, &spec.name);
            let id = self.create_named(project, &spec.volumes().collect(), &incoming, candidate.body.clone()).boxed().await?;
            awaited(gone, spec, self.populate_candidate(spec, &id).boxed()).await?;
            Ok::<_, DockerError>((candidate, id))
        });
        let created = future::join_all(creating).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
        match created.as_slice() {
            [(candidate @ Candidate { spec, deferred: Some(deferred), .. }, id)] => {
                awaited(gone, spec, self.prove(spec, deferred, id).boxed()).await?;
                self.set_aside(project, transaction, 0, candidate).boxed().await?;
            }
            stop_first => {
                let Caller { gone, asking } = caller;
                released(asking, stop_first.iter().map(|(candidate, _)| candidate)).await?;
                for (position, (candidate, _)) in stop_first.iter().enumerate().rev() {
                    self.set_aside(project, transaction, position, candidate).boxed().await?;
                }
                for (Candidate { spec, .. }, id) in stop_first {
                    awaited(&gone, spec, self.start(spec, id).boxed()).await?;
                }
            }
        }
        self.rename_each(created.iter().map(|(Candidate { spec, .. }, id)| (id, spec.name.clone()))).await?;
        Ok(created.into_iter().map(|(_, id)| id).collect())
    }

    async fn populate_candidate(&self, spec: &ContainerSpec, id: &str) -> Result<(), DockerError> {
        let exclusive = spec.uploads.iter().filter(|upload| upload.exclusive);
        stream::iter(exclusive)
            .then(async |upload| self.file_status(id, &upload.path).await?.is_none().ok_or_else(|| DockerError::Occupied { name: spec.name.clone(), path: upload.path.clone(), holder: "image" }))
            .try_collect::<()>()
            .await?;
        self.populate(spec, id).boxed().await
    }

    async fn prove(&self, spec: &ContainerSpec, DeferredSettings { aliases, restart_policy }: &DeferredSettings, id: &str) -> Result<(), DockerError> {
        self.launch(id).await?;
        let gone = || DockerError::NotReady { name: spec.name.clone(), reason: NotReady::Exited { exit: None, output: None } };
        let started = self.container(id).await?.ok_or_else(gone)?;
        let mut prober = Prober::new(self, &spec.project, &spec.probe, &started).await?;
        let proving = async {
            prober.wait(&spec.name, started.clone()).await?;
            let Some(networks) = aliases.as_ref().map(AsRef::<BTreeMap<String, EndpointSettings>>::as_ref) else { return Ok(()) };
            self.attach_aliases(&spec.project.namespace, &started, networks).await?;
            let attached = self.container(id).await?.ok_or_else(gone)?;
            let has_moved = networks.keys().any(|network| !started.addresses(network).eq(attached.addresses(network)));
            if has_moved { prober.wait(&spec.name, attached).await } else { Ok(()) }
        };
        let proved = proving.await;
        prober.close().await;
        proved?;
        self.keep_running(&spec.name, &started, &spec.probe, restart_policy.as_ref()).await
    }

    async fn keep_running(&self, name: &str, started: &Container, probe: &Probe, policy: Option<&RestartPolicy>) -> Result<(), DockerError> {
        let id = &started.id;
        let enabling = policy.map(|policy| self.update(id, ContainerUpdateBody { restart_policy: Some(policy.clone()), ..ContainerUpdateBody::default() }));
        OptionFuture::from(enabling).await.transpose()?;
        let ended = match self.container(id).await? {
            Some(current) if !current.is_running() => current.ended(),
            Some(current) if current.started == started.started => return Ok(()),
            Some(_) | None => NotReady::Exited { exit: None, output: None },
        };
        Err(DockerError::NotReady { name: name.to_owned(), reason: self.with_output(id, probe, ended).await })
    }

    async fn set_aside(&self, project: &Project, transaction: &str, position: usize, Candidate { predecessor, deferred, .. }: &Candidate) -> Result<(), DockerError> {
        let Some(planned @ Container { id, name, .. }) = predecessor else { return Ok(()) };
        let former = match self.container(id).await? {
            Some(former) if former.name == *name => former,
            None if ends_when_stopped(planned) => return Ok(()),
            Some(_) | None => return Err(DockerError::InputChanged { resource: Resource::Container(name.clone()) }),
        };
        let order = former.is_active().then_some(deferred.as_ref().map_or(Order::StopFirst, |_| Order::StartFirst));
        let aside = aside_name(project, transaction, order.into(), position, name);
        match (order, former.removes_itself()) {
            (Some(Order::StartFirst), true) => match self.rename(id, &aside).await {
                Err(ended) if ended.status() == Some(404) => Ok(()),
                renamed => renamed,
            },
            (Some(Order::StopFirst), true) => {
                match self.copy(project, &former, &aside_name(project, transaction, Role::Copy, position, name), copied(&former)?).boxed().await {
                    Err(refused) if matches!(refused.status(), Some(400 | 404)) => {
                        tracing::warn!(name, error = %Report::new(&refused), "no copy of a container that removes itself, so nothing of it is left if its successor fails");
                    }
                    copied => self.rename(&copied?, &aside).await?,
                }
                self.stop_and_remove(id).await
            }
            (Some(Order::StopFirst), false) => {
                self.rename(id, &aside).await?;
                self.stop(id).await
            }
            (Some(Order::StartFirst), false) | (None, _) => self.rename(id, &aside).await,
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

// --- [RETURNS]

impl Docker {
    pub async fn start_again(&self, project: &Project, id: &str, restart: Option<&RestartPolicy>, patience: Duration) -> Result<Returned, DockerError> {
        let former = self.returning(project, id).await?;
        self.return_aliases(&project.namespace, &former).await?;
        let started = self.launch_or_renew(project, &former, &former.name).await?;
        let probe = Probe::recorded(project, &started)?;
        let returned = self.ready_within(project, &probe, started, patience).await?;
        let keeping = restart.filter(|_| returned.refusal.is_none()).map(|policy| self.keep_running(&returned.container.name, &returned.container, &probe, Some(policy)));
        OptionFuture::from(keeping).await.transpose()?;
        Ok(returned)
    }

    pub async fn relaunch(&self, project: &Project, id: &str) -> Result<Container, DockerError> {
        let former = self.returning(project, id).await?;
        self.launch_or_renew(project, &former, &former.name).await
    }

    pub(crate) async fn returning(&self, project: &Project, id: &str) -> Result<Container, DockerError> {
        let missing = || DockerError::missing(id);
        let present = async || match self.container(id).await? {
            None => self.renewed(project, id).await?.ok_or_else(missing),
            Some(held) => Ok(held),
        };
        let (replacements, held) = (self.replacements_of(project).await?, present().await?);
        let name = replacements.iter().flat_map(Replacement::records).find(|record| record.id == held.id).map_or(&held.name, |record| &record.name).clone();
        let is_begun = |replacement: &Replacement| matches!(replacement.stage, Stage::Returning | Stage::Leaving) && replacement.concerns(&name);
        let begun = replacements.into_iter().filter(is_begun).collect::<Vec<_>>();
        let combined = |failure, other| DockerError::Cleanup { failure: Box::new(failure), cleanup: Box::new(other) };
        self.recover_each(project, begun).await.map_err(|failures| failures.into_nonempty_iter().reduce(combined))?;
        self.rejoined(&project.namespace, &present().await?.id).await?.ok_or_else(missing)
    }

    pub(crate) async fn launch_or_renew(&self, project: &Project, former: &Container, name: &str) -> Result<Container, DockerError> {
        const DRAWS: usize = 3;
        let drawn = former.drawn_ports(&project.namespace).collect::<BTreeSet<_>>();
        let stated = requested(former.inspection.host_config.as_ref()).filter_map(|published| published.port).filter(|port| !drawn.contains(port)).collect::<BTreeSet<_>>();
        let outlasts_a_failed_start = former.is_active() || !former.removes_itself();
        let launching = outlasts_a_failed_start.then(async || self.launch(&former.id).await.map(|_| former.id.clone()));
        let (mut started, mut taken) = (OptionFuture::from(launching).await, BTreeSet::new());
        loop {
            match started {
                Some(Err(DockerError::PortAllocated { port, .. })) if !stated.contains(&port) && taken.len() < DRAWS => _ = taken.insert(port),
                Some(started) => {
                    let id = started?;
                    break self.container(&id).await?.ok_or_else(|| DockerError::missing(name));
                }
                None => (),
            }
            started = Some(self.renew(project, &former.id, name, &taken).await);
        }
    }

    async fn renew(&self, project: &Project, former: &str, name: &str, taken: &BTreeSet<NonZero<u16>>) -> Result<String, DockerError> {
        let (docker, project, name, taken) = (self.clone(), project.clone(), name.to_owned(), taken.clone());
        let former = self.container(former).await?.ok_or_else(|| DockerError::missing(former))?;
        let renewing = async move {
            let transaction = transaction_id(&name);
            let earlier = Receipt::read(&project, former.labels()).map_or_default(|receipt| receipt.renews);
            let receipt = Receipt {
                transaction: transaction.clone(),
                position: 0,
                keeps_predecessor: false,
                predecessor: Some(Former { id: former.id.clone(), aliases: aliased(&former) }),
                renews: earlier.into_iter().chain([former.id.clone()]).collect(),
            };
            let body = docker.redrawn(&project, &former, &receipt, &taken).await?;
            let id = docker.copy(&project, &former, &aside_name(&project, &transaction, Role::Incoming, 0, &name), body).await?;
            let exchanging = async {
                docker.launch(&id).await?;
                let aside = (former.name == name).then(|| aside_name(&project, &transaction, Role::Stopped, 0, &name));
                OptionFuture::from(aside.map(async |aside| docker.rename(&former.id, &aside).await)).await.transpose()?;
                docker.rename(&id, &name).await
            };
            match exchanging.await {
                Ok(()) => {
                    tracing::warn!(name, former = former.id, container = id, taken = %taken.iter().format(", "), "a container runs again as its copy, with another number for each host port in use");
                    docker.stop_and_remove(&former.id).await.map(|()| id)
                }
                Err(failure) => {
                    let docker = docker.unfenced();
                    let undoing = async {
                        docker.stop_and_remove(&id).await?;
                        docker.rename(&former.id, &former.name).await
                    };
                    DockerError::cleaned(Err(failure), undoing.await)
                }
            }
        };
        self.finishing(Box::pin(renewing)).await
    }

    async fn redrawn(&self, project: &Project, former: &Container, receipt: &Receipt, taken: &BTreeSet<NonZero<u16>>) -> Result<ContainerCreateBody, DockerError> {
        let mut body = copied(former)?;
        let bindings = body.host_config.iter_mut().flat_map(|host| host.port_bindings.iter_mut().flat_map(HashMap::values_mut)).flatten().flatten();
        let is_taken = |binding: &&mut PortBinding| binding.host_port.as_deref().and_then(|port| port.parse::<NonZero<u16>>().ok()).is_some_and(|port| taken.contains(&port));
        bindings.filter(is_taken).for_each(|binding| binding.host_port = None);
        let drawn = self.assign_ports(body.host_config.as_mut()).await?;
        let kept = former.drawn_ports(&project.namespace).filter(|port| !taken.contains(port));
        let recorded = project.namespace.keyed([(Label::Replacement, serde_json::to_string(receipt)?)]).chain(project.namespace.drawn(drawn.into_iter().chain(kept)));
        body.labels.get_or_insert_default().extend(recorded);
        Ok(body)
    }
}

fn abandoned(spec: &ContainerSpec) -> DockerError { DockerError::NotReady { name: spec.name.clone(), reason: NotReady::Abandoned } }

async fn awaited(gone: &CancellationToken, spec: &ContainerSpec, starting: BoxFuture<'_, Result<(), DockerError>>) -> Result<(), DockerError> {
    gone.run_until_cancelled(starting).await.unwrap_or_else(|| Err(abandoned(spec)))
}

async fn released<'candidate>(asking: oneshot::Sender<Question>, candidates: impl Iterator<Item = &'candidate Candidate>) -> Result<(), DockerError> {
    let (specs, stopping): (Vec<_>, Vec<_>) = candidates.filter_map(|candidate| Some((&candidate.spec, candidate.predecessor.clone().filter(Container::is_active)?))).unzip();
    let Some(spec) = specs.first() else { return Ok(()) };
    let (answer, answered) = oneshot::channel();
    drop(asking.send(Question { stopping, answer }));
    answered.await.map_err(|_| abandoned(spec))
}
