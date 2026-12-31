use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use backon::{ConstantBuilder, Retryable};
use bollard::models::{ContainerCreateBody, ContainerUpdateBody, RestartPolicy};
use futures::future::{self, BoxFuture, FutureExt, OptionFuture};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use super::records::{Receipt, Role, aside_name, is_aside};
use super::storage::inherit_storage;
use super::{Handover, Member, Replacement, Stage};
use crate::client::ProjectClient;
use crate::containers::health::{Probe, Prober, Returned};
use crate::containers::specification::{ContainerSpec, unannounced};
use crate::containers::{Container, succession::Order};
use crate::errors::{DockerError, NotReady};
use crate::ownership::{ConflictReason, Label, Resource};
use crate::ports::requested;

// --- [TYPES] ---------------------------------------------------------------------------

struct Candidate {
    spec: ContainerSpec,
    body: ContainerCreateBody,
    predecessor: Option<Container>,
    order: Option<Order>,
}

struct Question {
    stopping: Vec<Container>,
    answer: oneshot::Sender<()>,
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

impl ProjectClient {
    pub(in crate::projects) async fn replace<E: From<DockerError>>(&self, members: NEVec<Member>, before_stop: &impl AsyncFn(&[Container]) -> Result<(), E>) -> Result<Vec<String>, NEVec<E>> {
        let (client, (caller, mut questions)) = (self.owning(&members.first().spec), mpsc::channel(1));
        let replacing = self.finishing(Box::pin(async move { client.exchange(&members, &caller).await }));
        let answering = async {
            while let Some(Question { stopping, answer }) = questions.recv().await {
                before_stop(&stopping).await?;
                _ = answer.send(());
            }
            Ok(())
        };
        match future::join(replacing, answering).await {
            (replaced, Ok(())) => replaced.map_err(|failure| NEVec::new(failure.into())),
            (replaced, Err(refusal)) => {
                let failures = replaced.err().into_iter().flat_map(NEVec::<DockerError>::from).filter(|failure| !matches!(failure, DockerError::NotReady { reason: NotReady::Abandoned, .. }));
                let mut refused = NEVec::new(refusal);
                refused.extend(failures.map(E::from));
                Err(refused)
            }
        }
    }

    async fn prepare(&self, transaction: Uuid, members: &NEVec<Member>, keeps_predecessor: bool) -> Result<Vec<Candidate>, DockerError> {
        let unsettled = self.read_replacements().await?.into_iter().find(|replacement| members.iter().any(|member| replacement.concerns(&member.spec)));
        unsettled.map_or(Ok(()), |replacement| Err(replacement.conflict(ConflictReason::Replacement)))?;
        let is_alone = members.len() == NonZero::<usize>::MIN;
        let preparing = members.iter().cloned().enumerate().map(|(position, member)| {
            let receipt = Receipt { transaction, position, keeps_predecessor, predecessor: None, renews: Vec::new() };
            self.prepare_candidate(member, is_alone, receipt)
        });
        DockerError::gather(future::join_all(preparing).await)
    }

    async fn prepare_candidate(&self, Member { spec, predecessor, .. }: Member, is_alone: bool, receipt: Receipt) -> Result<Candidate, DockerError> {
        let (predecessor, requested) = future::join(self.predecessor(&spec, predecessor.as_deref()), self.container_body(&spec)).await;
        let (predecessor, (body, storage)) = (predecessor?, requested?);
        let mounted = predecessor.as_ref().and_then(|predecessor| predecessor.inspection.mounts.as_deref()).unwrap_or_default();
        let archived = match (&spec.revision, mounted) {
            (Some(revision), [_, ..]) => revision.files().await?,
            (Some(_) | None, _) => Vec::new(),
        };
        let body = inherit_storage(&spec, body, &storage, mounted, &archived)?;
        let order = spec.order_after(predecessor.as_ref(), &body, is_alone, receipt.keeps_predecessor)?;
        let mut body = match order {
            Some(Order::StartFirst) => unannounced(body),
            Some(Order::StopFirst) | None => body,
        };
        let receipt = serde_json::to_string(&Receipt { predecessor: predecessor.as_ref().map(|predecessor| predecessor.id.clone()), ..receipt })?;
        body.labels.get_or_insert_default().extend(self.project.namespace.keyed([(Label::Replacement, receipt)]));
        Ok(Candidate { spec, body, predecessor, order })
    }

    async fn predecessor(&self, spec: &ContainerSpec, expected: Option<&str>) -> Result<Option<Container>, DockerError> {
        let (current, planned) = future::join(self.container(&spec.name), OptionFuture::from(expected.map(|id| self.current(id)))).await;
        let (current, planned) = (current?, planned.transpose()?.flatten());
        let is_expected =
            current.is_none_or(|current| planned.as_ref().is_some_and(|planned| planned.id == current.id)) && planned.as_ref().is_none_or(|planned| spec.names().any(|name| *name == planned.name));
        is_expected.then_some(planned).ok_or_else(|| DockerError::InputChanged { resource: Resource::Container(spec.name.clone()) })
    }
}

// --- [EXCHANGE]

impl ProjectClient {
    async fn exchange(&self, members: &NEVec<Member>, caller: &mpsc::Sender<Question>) -> Result<Vec<String>, DockerError> {
        let keeps_predecessor = members.iter().any(|member| member.spec.keeps_predecessor);
        let is_lost = |failure: &DockerError| failure.allocated_port().is_some_and(|port| !members.iter().any(|member| member.spec.states_port(port)));
        let attempt = || {
            let exchanging = async {
                let transaction = Uuid::new_v4();
                let candidates = awaited(caller, &members.first().spec, self.prepare(transaction, members, keeps_predecessor).boxed()).await?;
                match self.install_candidates(transaction, candidates, caller).boxed().await {
                    Ok(ids) if keeps_predecessor => Ok(ids),
                    installed => self.conclude(transaction, installed).await,
                }
            };
            exchanging.boxed()
        };
        let attempts = ConstantBuilder::default().with_delay(Duration::ZERO).with_max_times(2);
        let exchanged = attempt.retry(attempts).when(|failure| failure.failures().all(is_lost)).await;
        exchanged.inspect_err(|failure| {
            if caller.is_closed() {
                tracing::warn!(error = %Report::new(failure), "went back to the earlier containers, as nobody waits for their replacement");
            }
        })
    }

    async fn install_candidates(&self, transaction: Uuid, candidates: Vec<Candidate>, caller: &mpsc::Sender<Question>) -> Result<Vec<String>, DockerError> {
        let creating = candidates.into_iter().enumerate().map(async |(position, candidate)| {
            let spec = &candidate.spec;
            (!caller.is_closed()).ok_or_else(|| abandoned(spec))?;
            let incoming = aside_name(&self.project, transaction, Role::Incoming, position, &spec.name);
            let id = self.create_named(&spec.volumes().collect(), &incoming, candidate.body.clone()).boxed().await?;
            awaited(caller, spec, self.populate(spec, &id).boxed()).await?;
            Ok::<_, DockerError>((candidate, id))
        });
        let created = DockerError::gather(future::join_all(creating).await)?;
        match created.as_slice() {
            [(candidate @ Candidate { spec, order: Some(Order::StartFirst), .. }, id)] => {
                awaited(caller, spec, self.prove(spec, id).boxed()).await?;
                self.set_aside(transaction, 0, candidate).boxed().await?;
            }
            stop_first => {
                released(caller, stop_first.iter().map(|(candidate, _)| candidate)).await?;
                for (position, (candidate, _)) in stop_first.iter().enumerate().rev() {
                    self.set_aside(transaction, position, candidate).boxed().await?;
                }
                for (Candidate { spec, .. }, id) in stop_first {
                    awaited(caller, spec, self.start(spec, id).boxed()).await?;
                }
            }
        }
        self.rename_each(created.iter().map(|(Candidate { spec, .. }, id)| (id, spec.name.clone()))).await?;
        Ok(created.into_iter().map(|(_, id)| id).collect())
    }

    async fn prove(&self, spec: &ContainerSpec, id: &str) -> Result<(), DockerError> {
        self.launch(id).await?;
        let gone = || DockerError::NotReady { name: spec.name.clone(), reason: NotReady::Exited { exit: None, output: None } };
        let started = self.container(id).await?.ok_or_else(gone)?;
        let named = spec.networks().map(|(network, endpoint)| (network.clone(), endpoint.clone())).collect::<BTreeMap<_, _>>();
        let mut prober = Prober::new(self, &spec.probe, &started).await?;
        let proving = async {
            prober.wait(&spec.name, started.clone()).await?;
            self.attach_aliases(&started, &named).await?;
            let attached = self.container(id).await?.ok_or_else(gone)?;
            let has_moved = named.keys().any(|network| !started.addresses(network).eq(attached.addresses(network)));
            if has_moved { prober.wait(&spec.name, attached).await } else { Ok(()) }
        };
        let proved = proving.await;
        prober.close().await;
        proved?;
        self.keep_running(&spec.name, &started, spec.body.host_config.as_ref().and_then(|host| host.restart_policy.as_ref())).await
    }

    async fn keep_running(&self, name: &str, started: &Container, policy: Option<&RestartPolicy>) -> Result<(), DockerError> {
        let id = &started.id;
        let enabling = policy.map(|policy| self.update(id, ContainerUpdateBody { restart_policy: Some(policy.clone()), ..ContainerUpdateBody::default() }));
        OptionFuture::from(enabling).await.transpose()?;
        let ended = match self.container(id).await? {
            Some(current) if !current.is_running() => current.ended(),
            Some(current) if current.started == started.started => return Ok(()),
            Some(_) | None => NotReady::Exited { exit: None, output: None },
        };
        Err(DockerError::NotReady { name: name.to_owned(), reason: self.with_output(id, ended).await })
    }

    async fn set_aside(&self, transaction: Uuid, position: usize, Candidate { predecessor, order, .. }: &Candidate) -> Result<(), DockerError> {
        let Some(planned @ Container { id, name, .. }) = predecessor else { return Ok(()) };
        let changed = || DockerError::InputChanged { resource: Resource::Container(name.clone()) };
        let setting = async {
            let former = self.container(id).await?.filter(|former| former.name == *name).ok_or_else(changed)?;
            let role = match order {
                _ if !former.is_active() => Role::Stopped,
                Some(Order::StartFirst) => Role::StartFirst,
                Some(Order::StopFirst) | None => Role::StopFirst,
            };
            let aside = aside_name(&self.project, transaction, role, position, name);
            match role {
                Role::StopFirst if former.removes_itself() => {
                    match self.copy(id, name, Uuid::new_v4(), &BTreeSet::new()).boxed().await {
                        Err(refused) if matches!(refused.status(), Some(400 | 404)) => {
                            tracing::warn!(name, error = %Report::new(&refused), "no copy of a container that removes itself, so nothing of it is left if its successor fails");
                        }
                        copied => {
                            let copy = copied?;
                            DockerError::undone(self.rename(&copy, &aside).await, self.stop_and_remove(&copy)).await?;
                        }
                    }
                    self.stop_and_remove(id).await
                }
                Role::StopFirst => {
                    self.rename(id, &aside).await?;
                    self.stop(id).await
                }
                Role::Installed | Role::Incoming | Role::Stopped | Role::StartFirst => self.rename(id, &aside).await,
            }
        };
        match setting.await {
            Err(_) if matches!(self.container(id).await, Ok(None)) => planned.removes_itself().ok_or_else(changed),
            set => set,
        }
    }
}

impl ProjectClient {
    pub(crate) async fn start(&self, spec: &ContainerSpec, id: &str) -> Result<(), DockerError> {
        if !spec.started {
            return Ok(());
        }
        self.launch(id).await?;
        self.wait_ready(spec, id).await
    }

    pub(in crate::projects) async fn resume(&self, spec: &ContainerSpec, held: &Container) -> Result<String, DockerError> {
        if held.is_active() {
            return self.wait_ready(spec, &held.id).await.map(|()| held.id.clone());
        }
        self.upload(&held.id, &spec.uploads).await?;
        let started = self.launch_or_renew(held).await?;
        DockerError::undone(self.wait_ready(spec, &started.id).await, self.stop(&started.id)).await.map(|()| started.id)
    }
}

// --- [RETURNS]

impl ProjectClient {
    pub async fn start_again(&self, id: &str, restart: Option<&RestartPolicy>, patience: Duration) -> Result<Returned, DockerError> {
        let started = self.relaunch(id).await?;
        let probe = Probe::recorded(&self.project, &started)?;
        let Returned { container, refusal } = self.ready_within(&probe, started, patience).await?;
        match (refusal, restart) {
            (Some(reason), _) if !container.is_active() => Err(DockerError::NotReady { name: container.name, reason }),
            (None, Some(policy)) => self.keep_running(&container.name, &container, Some(policy)).await.map(|()| Returned { container, refusal: None }),
            (refusal, _) => Ok(Returned { container, refusal }),
        }
    }

    pub async fn relaunch(&self, id: &str) -> Result<Container, DockerError> {
        let former = self.returning(id).await?;
        self.return_aliases(&former).await?;
        self.launch_or_renew(&former).await
    }

    pub(crate) async fn returning(&self, id: &str) -> Result<Container, DockerError> {
        let missing = || DockerError::missing(id);
        self.abandoned().await;
        let held = self.current(id).await?.ok_or_else(missing)?;
        let is_begun = |replacement: &Replacement| matches!(replacement.stage, Stage::Begun(_)) && replacement.records().any(|record| record.id == held.id || record.name == held.name);
        self.settle_each(is_begun, None).await?;
        self.rejoined(&self.current(id).await?.ok_or_else(missing)?.id).await
    }

    pub(crate) async fn launch_or_renew(&self, former: &Container) -> Result<Container, DockerError> {
        let taken = match self.launch_as_it_is(former, &former.name).await? {
            Either::Left(started) => return Ok(started),
            Either::Right(taken) => taken,
        };
        let (client, former) = (self.clone(), former.clone());
        let renewing = async move {
            let Container { id, name, .. } = &former;
            let (copy, transaction) = client.start_copy(&former, name, taken).await?;
            let exchanging = async {
                let succeeded = client.read_replacements().await?.into_iter().find(|replacement| replacement.successors.iter().any(|record| record.id == *id));
                OptionFuture::from(succeeded.map(async |replacement| client.hand_over(&replacement, Handover::Complete).await)).await.transpose()?;
                client.rename(id, &aside_name(&client.project, transaction, Role::Stopped, 0, name)).await?;
                client.rename(&copy.id, name).await
            };
            client.conclude(transaction, exchanging.await).await?;
            Ok(Container { name: name.clone(), ..copy })
        };
        self.finishing(Box::pin(renewing)).await
    }

    pub(super) async fn start_or_copy(&self, former: &Container, name: &str) -> Result<(Container, Option<Uuid>), DockerError> {
        match self.launch_as_it_is(former, name).await? {
            Either::Left(started) => Ok((started, None)),
            Either::Right(taken) => self.start_copy(former, name, taken).await.map(|(copy, transaction)| (copy, Some(transaction))),
        }
    }

    async fn launch_as_it_is(&self, former: &Container, name: &str) -> Result<Either<Container, BTreeSet<NonZero<u16>>>, DockerError> {
        let goes_with_a_failed_start = former.removes_itself() && !former.is_active() && !is_aside(&self.project, name);
        if goes_with_a_failed_start {
            return Ok(Either::Right(BTreeSet::new()));
        }
        match self.launch(&former.id).await {
            Ok(_) => self.container(&former.id).await?.map(Either::Left).ok_or_else(|| DockerError::missing(name)),
            Err(refused) => self.lost_port(former, name, &refused).map(|port| Either::Right(BTreeSet::from([port]))).ok_or(refused),
        }
    }

    async fn start_copy(&self, former: &Container, name: &str, mut taken: BTreeSet<NonZero<u16>>) -> Result<(Container, Uuid), DockerError> {
        const DRAWS: usize = 3;
        loop {
            let transaction = Uuid::new_v4();
            let copy = self.copy(&former.id, name, transaction, &taken).boxed().await?;
            let Err(refused) = DockerError::undone(self.launch(&copy).await, self.stop_and_remove(&copy)).await else {
                tracing::warn!(name, former = former.id, container = copy, taken = %taken.iter().format(", "), "a container runs again as its copy, with another number for each host port in use");
                break Ok((self.container(&copy).await?.ok_or_else(|| DockerError::missing(name))?, transaction));
            };
            taken.insert(self.lost_port(former, name, &refused).filter(|_| taken.len() < DRAWS).ok_or(refused)?);
        }
    }

    fn lost_port(&self, former: &Container, name: &str, refused: &DockerError) -> Option<NonZero<u16>> {
        let is_drawn = |port: NonZero<u16>| former.drawn_ports(&self.project.namespace).any(|drawn| drawn == port);
        let is_stated = |port: NonZero<u16>| requested(former.inspection.host_config.as_ref()).any(|published| published.port == Some(port));
        refused.allocated_port().filter(|&port| !is_aside(&self.project, name) && (is_drawn(port) || !is_stated(port)))
    }
}

fn abandoned(spec: &ContainerSpec) -> DockerError { DockerError::NotReady { name: spec.name.clone(), reason: NotReady::Abandoned } }

async fn awaited<T>(caller: &mpsc::Sender<Question>, spec: &ContainerSpec, work: BoxFuture<'_, Result<T, DockerError>>) -> Result<T, DockerError> {
    tokio::select! {
        biased;
        () = caller.closed() => Err(abandoned(spec)),
        done = work => done,
    }
}

async fn released<'candidate>(caller: &mpsc::Sender<Question>, candidates: impl Iterator<Item = &'candidate Candidate>) -> Result<(), DockerError> {
    let (specs, stopping): (Vec<_>, Vec<_>) = candidates.filter_map(|candidate| Some((&candidate.spec, candidate.predecessor.clone().filter(Container::is_active)?))).unzip();
    let Some(spec) = specs.first() else { return Ok(()) };
    let (answer, answered) = oneshot::channel();
    drop(caller.send(Question { stopping, answer }).await);
    answered.await.map_err(|_| abandoned(spec))
}
