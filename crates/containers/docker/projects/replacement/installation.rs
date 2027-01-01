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

use super::storage::inherit_storage;
use super::{Handover, Member, Receipt, Replacement, Role, Stage, aside_name, is_aside};
use crate::client::ProjectClient;
use crate::containers::health::Prober;
use crate::containers::specification::{ContainerSpec, unannounced};
use crate::containers::{Container, succession::Order};
use crate::errors::{DockerError, NotReady};
use crate::ownership::{ConflictReason, Label, Resource};
use crate::ports::requested;

// --- [TYPES] ---------------------------------------------------------------------------

struct Candidate<'member> {
    spec: &'member ContainerSpec,
    id: String,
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

    async fn prepare(&self, spec: &ContainerSpec, expected: Option<&str>, is_alone: bool, receipt: Receipt) -> Result<(ContainerCreateBody, Option<Container>, Option<Order>), DockerError> {
        let expected = OptionFuture::from(expected.map(|id| self.current(id)));
        let (current, planned, requested) = future::join3(self.container(&spec.name), expected, self.container_body(spec)).await;
        let (current, predecessor, (body, storage)) = (current?, planned.transpose()?.flatten(), requested?);
        let is_planned = current.is_none_or(|current| predecessor.as_ref().is_some_and(|planned| planned.id == current.id));
        let is_named = predecessor.as_ref().is_none_or(|planned| spec.names().any(|name| *name == planned.name));
        (is_planned && is_named).ok_or_else(|| DockerError::InputChanged { resource: Resource::Container(spec.name.clone()) })?;

        let mounted = predecessor.as_ref().and_then(|predecessor| predecessor.inspection.mounts.as_deref()).unwrap_or_default();
        let archived = match (&spec.revision, mounted) {
            (Some(revision), [_, ..]) => revision.files().await?,
            (Some(_) | None, _) => Vec::new(),
        };
        let body = inherit_storage(spec, body, &storage, mounted, &archived)?;
        let order = spec.order_after(predecessor.as_ref(), &body, is_alone, receipt.keeps_predecessor)?;
        let mut body = if order == Some(Order::StartFirst) { unannounced(body) } else { body };
        let receipt = serde_json::to_string(&Receipt { predecessor: predecessor.as_ref().map(|predecessor| predecessor.id.clone()), ..receipt })?;
        body.labels.get_or_insert_default().extend(self.project.namespace.keyed([(Label::Replacement, receipt)]));
        Ok((body, predecessor, order))
    }
}

// --- [EXCHANGE]

impl ProjectClient {
    pub(crate) async fn start(&self, spec: &ContainerSpec, id: &str) -> Result<(), DockerError> {
        if !spec.started {
            return Ok(());
        }
        self.launch(id).await?;
        self.wait_ready(&self.present(id, &spec.name).await?).await
    }

    pub(in crate::projects) async fn resume(&self, spec: &ContainerSpec, held: &Container) -> Result<String, DockerError> {
        if held.is_active() {
            return self.wait_ready(&self.present(&held.id, &spec.name).await?).await.map(|()| held.id.clone());
        }
        self.upload(&held.id, &spec.uploads).await?;
        let started = self.launch_or_renew(held).await?;
        DockerError::undone(self.wait_ready(&started).await, self.stop(&started.id)).await.map(|()| started.id)
    }

    async fn exchange(&self, members: &NEVec<Member>, caller: &mpsc::Sender<Question>) -> Result<Vec<String>, DockerError> {
        let keeps_predecessor = members.iter().any(|member| member.spec.keeps_predecessor);
        let is_lost = |failure: &DockerError| failure.allocated_port().is_some_and(|port| !members.iter().any(|member| member.spec.states_port(port)));
        let attempt = || {
            let exchanging = async {
                let transaction = Uuid::new_v4();
                match self.install_members(transaction, members, keeps_predecessor, caller).boxed().await {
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

    async fn install_members(&self, transaction: Uuid, members: &NEVec<Member>, keeps_predecessor: bool, caller: &mpsc::Sender<Question>) -> Result<Vec<String>, DockerError> {
        let unsettled = self.read_replacements().await?.into_iter().find(|replacement| members.iter().any(|member| replacement.concerns(&member.spec)));
        unsettled.map_or(Ok(()), |replacement| Err(replacement.conflict(ConflictReason::Replacement)))?;
        let is_alone = members.len() == NonZero::<usize>::MIN;
        let creating = members.iter().enumerate().map(async |(position, Member { spec, predecessor, .. })| {
            let receipt = Receipt { transaction, position, keeps_predecessor, predecessor: None, renews: Vec::new() };
            let (body, predecessor, order) = awaited(caller, spec, self.prepare(spec, predecessor.as_deref(), is_alone, receipt).boxed()).await?;
            let incoming = aside_name(&self.project, transaction, Role::Incoming, position, &spec.name);
            let id = self.create_named(&spec.volumes().collect(), &incoming, body).boxed().await?;
            awaited(caller, spec, self.populate(spec, &id).boxed()).await?;
            Ok::<_, DockerError>(Candidate { spec, id, predecessor, order })
        });
        let candidates = DockerError::gather(future::join_all(creating).await)?;
        match candidates.as_slice() {
            [candidate @ Candidate { spec, id, order: Some(Order::StartFirst), .. }] => {
                awaited(caller, spec, self.prove(spec, id).boxed()).await?;
                self.set_aside(transaction, 0, candidate).boxed().await?;
            }
            stop_first => {
                let stopping = stop_first.iter().filter_map(|candidate| candidate.predecessor.clone().filter(Container::is_active)).collect::<Vec<_>>();
                if !stopping.is_empty() {
                    let (answer, answered) = oneshot::channel();
                    drop(caller.send(Question { stopping, answer }).await);
                    answered.await.map_err(|_| abandoned(&members.first().spec))?;
                }
                for (position, candidate) in stop_first.iter().enumerate().rev() {
                    self.set_aside(transaction, position, candidate).boxed().await?;
                }
                for Candidate { spec, id, .. } in stop_first {
                    awaited(caller, spec, self.start(spec, id).boxed()).await?;
                }
            }
        }
        self.rename_each(candidates.iter().map(|Candidate { spec, id, .. }| (id, spec.name.clone()))).await?;
        Ok(candidates.into_iter().map(|candidate| candidate.id).collect())
    }

    async fn prove(&self, spec: &ContainerSpec, id: &str) -> Result<(), DockerError> {
        self.launch(id).await?;
        let started = self.present(id, &spec.name).await?;
        let named = spec.networks().map(|(network, endpoint)| (network.clone(), endpoint.clone())).collect::<BTreeMap<_, _>>();
        let mut prober = Prober::new(self, &started).await?;
        let proving = async {
            prober.wait(&started).await?;
            self.attach_aliases(&started, &named).await?;
            let attached = self.present(id, &spec.name).await?;
            let has_moved = named.keys().any(|network| !started.addresses(network).eq(attached.addresses(network)));
            if has_moved { prober.wait(&attached).await } else { Ok(()) }
        };
        let proved = proving.await;
        prober.close().await;
        proved?;
        self.keep_running(&started, spec.body.host_config.as_ref().and_then(|host| host.restart_policy.as_ref())).await
    }

    async fn keep_running(&self, Container { id, name, started, .. }: &Container, policy: Option<&RestartPolicy>) -> Result<(), DockerError> {
        let enabling = policy.map(|policy| self.update(id, ContainerUpdateBody { restart_policy: Some(policy.clone()), ..ContainerUpdateBody::default() }));
        OptionFuture::from(enabling).await.transpose()?;
        let ended = match self.container(id).await? {
            Some(current) if !current.is_running() => current.ended(),
            Some(current) if current.started == *started => return Ok(()),
            Some(_) | None => NotReady::Exited { exit: None, output: None },
        };
        Err(DockerError::NotReady { name: self.project.declared_name(name).to_owned(), reason: self.with_output(id, ended).await })
    }

    async fn set_aside(&self, transaction: Uuid, position: usize, Candidate { predecessor, order, .. }: &Candidate<'_>) -> Result<(), DockerError> {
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

fn abandoned(spec: &ContainerSpec) -> DockerError { DockerError::NotReady { name: spec.name.clone(), reason: NotReady::Abandoned } }

async fn awaited<T>(caller: &mpsc::Sender<Question>, spec: &ContainerSpec, work: BoxFuture<'_, Result<T, DockerError>>) -> Result<T, DockerError> {
    tokio::select! {
        biased;
        () = caller.closed() => Err(abandoned(spec)),
        done = work => done,
    }
}

// --- [RETURNS]

impl ProjectClient {
    pub async fn start_again(&self, id: &str, restart: Option<&RestartPolicy>, patience: Duration) -> Result<(Container, Option<NotReady>), DockerError> {
        let (container, refusal) = self.readiness(&self.relaunch(id).await?, patience).await?;
        match (refusal, restart) {
            (Some(reason), _) if !container.is_active() => Err(DockerError::NotReady { name: container.name, reason }),
            (None, Some(policy)) => self.keep_running(&container, Some(policy)).await.map(|()| (container, None)),
            (refusal, _) => Ok((container, refusal)),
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
                tracing::warn!(name, former = former.id, container = copy, taken = %taken.iter().format(", "), "a container runs again as its copy, with another number for each taken port");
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
