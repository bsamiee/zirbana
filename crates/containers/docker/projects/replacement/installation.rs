use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;

use backon::{ConstantBuilder, Retryable};
use bollard::models::{ContainerCreateBody, ContainerUpdateBody, EndpointSettings, PortBinding, RestartPolicy, RestartPolicyNameEnum};
use futures::future::{self, BoxFuture, OptionFuture};
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use tokio::sync::{mpsc, oneshot};

use super::records::{Receipt, Role, aside_name, transaction_id};
use super::storage::{copied, inherit_storage};
use super::{Handover, Member, Replacement, Stage};
use crate::client::ProjectClient;
use crate::containers::health::{Probe, Prober, Returned};
use crate::containers::{Container, specification::ContainerSpec, succession::Order};
use crate::errors::{DockerError, NotReady};
use crate::ownership::{Conflict, Label, Resource};
use crate::ports::requested;

// --- [TYPES] ---------------------------------------------------------------------------

struct Candidate {
    spec: ContainerSpec,
    body: ContainerCreateBody,
    predecessor: Option<Container>,
    deferred: Option<DeferredSettings>,
}

struct DeferredSettings {
    aliases: BTreeMap<String, EndpointSettings>,
    restart_policy: Option<RestartPolicy>,
}

impl DeferredSettings {
    fn take(body: &mut ContainerCreateBody) -> Self {
        let endpoints = body.networking_config.iter_mut().filter_map(|config| config.endpoints_config.as_mut()).flat_map(HashMap::iter_mut);
        let aliases = endpoints.filter_map(|(network, endpoint)| {
            let aliases = endpoint.aliases.take().filter(|aliases| !aliases.is_empty())?;
            Some((network.clone(), EndpointSettings { aliases: Some(aliases), ..endpoint.clone() }))
        });
        let aliases = aliases.collect();
        let never = RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() };
        let stated = body.host_config.as_mut().and_then(|host| host.restart_policy.replace(never));
        Self { aliases, restart_policy: stated.filter(|policy| !matches!(policy.name, None | Some(RestartPolicyNameEnum::NO | RestartPolicyNameEnum::EMPTY))) }
    }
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
        let client = self.owning(&members.first().spec);
        if let [Member { spec, predecessor: None, .. }] = members.as_ref().as_slice()
            && spec.uploads.is_empty()
            && spec.revision.is_none()
            && !spec.keeps_predecessor
            && requested(spec.body.host_config.as_ref()).all(|published| published.port.is_some())
        {
            return client.install_first(spec).await.map(|id| vec![id]).map_err(|failure| NEVec::new(failure.into()));
        }
        let (caller, mut questions) = mpsc::channel(1);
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

    async fn install_first(&self, spec: &ContainerSpec) -> Result<String, DockerError> {
        let (body, storage) = self.container_body(spec).await?;
        let id = self.create_named(&spec.volumes().collect(), &spec.name, inherit_storage(spec, body, &storage, &[], &[])?).await?;
        match self.start(spec, &id).await {
            Ok(()) => Ok(id),
            Err(failure) => DockerError::cleaned(Err(failure), self.stop_and_remove(&id).await),
        }
    }

    async fn prepare(&self, transaction: &str, members: &NEVec<Member>, keeps_predecessor: bool) -> Result<Vec<Candidate>, DockerError> {
        self.settle_each(|replacement| members.iter().any(|member| member.spec.names().any(|name| replacement.concerns(name))), |_| None).await?;
        let is_alone = members.len() == NonZero::<usize>::MIN;
        let preparing = members.iter().cloned().enumerate().map(|(position, member)| {
            let receipt = Receipt { transaction: transaction.to_owned(), position, keeps_predecessor, predecessor: None, renews: Vec::new() };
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
        let mut body = inherit_storage(&spec, body, &storage, mounted, &archived)?;
        let order = spec.order_after(predecessor.as_ref(), &body, is_alone, receipt.keeps_predecessor)?;
        let deferred = (order == Some(Order::StartFirst)).then(|| DeferredSettings::take(&mut body));
        let receipt = serde_json::to_string(&Receipt { predecessor: predecessor.as_ref().map(|predecessor| predecessor.id.clone()), ..receipt })?;
        body.labels.get_or_insert_default().extend(self.project.namespace.keyed([(Label::Replacement, receipt)]));
        Ok(Candidate { spec, body, predecessor, deferred })
    }

    async fn predecessor(&self, spec: &ContainerSpec, expected: Option<&str>) -> Result<Option<Container>, DockerError> {
        let (current, planned) = future::join(self.container(&spec.name), OptionFuture::from(expected.map(|id| self.current(id)))).await;
        let (current, planned) = (current?, planned.transpose()?.flatten());
        let taken = [&current, &planned].into_iter().flatten().find_map(|container| self.project.conflict(container.labels(), Some(&container.id)));
        Conflict::over(Resource::Container(spec.name.clone()), taken)?;
        let is_expected =
            current.is_none_or(|current| planned.as_ref().is_some_and(|planned| planned.id == current.id)) && planned.as_ref().is_none_or(|planned| spec.names().any(|name| *name == planned.name));
        is_expected.then_some(planned).ok_or_else(|| DockerError::InputChanged { resource: Resource::Container(spec.name.clone()) })
    }
}

// --- [EXCHANGE]

impl ProjectClient {
    async fn exchange(&self, members: &NEVec<Member>, caller: &mpsc::Sender<Question>) -> Result<Vec<String>, DockerError> {
        let is_lost = |failure: &DockerError| matches!(failure, DockerError::PortAllocated { port, .. } if !members.iter().any(|member| member.spec.states_port(*port)));
        let attempts = ConstantBuilder::default().with_delay(Duration::ZERO).with_max_times(2);
        let attempt = || self.exchange_once(members, caller).boxed();
        attempt.retry(attempts).when(|failure| failure.failures().all(is_lost)).await
    }

    async fn exchange_once(&self, members: &NEVec<Member>, caller: &mpsc::Sender<Question>) -> Result<Vec<String>, DockerError> {
        let spec = &members.first().spec;
        let (transaction, keeps_predecessor) = (transaction_id(&spec.name), members.iter().any(|member| member.spec.keeps_predecessor));
        let candidates = awaited(caller, spec, self.prepare(&transaction, members, keeps_predecessor).boxed()).await?;
        match self.install_candidates(&transaction, candidates, caller).boxed().await {
            Ok(ids) if keeps_predecessor => Ok(ids),
            Ok(ids) => self.settle_own(&transaction, Handover::Complete).await.map(|()| ids),
            Err(failure) => {
                let failure = failure.beside(self.settle_own(&transaction, Handover::RollBack).await.err());
                if caller.is_closed() {
                    tracing::warn!(error = %Report::new(&failure), "went back to the earlier containers, as nobody waits for their replacement");
                }
                Err(failure)
            }
        }
    }

    async fn install_candidates(&self, transaction: &str, candidates: Vec<Candidate>, caller: &mpsc::Sender<Question>) -> Result<Vec<String>, DockerError> {
        let creating = candidates.into_iter().enumerate().map(async |(position, candidate)| {
            let spec = &candidate.spec;
            (!caller.is_closed()).ok_or_else(|| abandoned(spec))?;
            let incoming = aside_name(&self.project, transaction, Role::Incoming, position, &spec.name);
            let id = self.create_named(&spec.volumes().collect(), &incoming, candidate.body.clone()).boxed().await?;
            awaited(caller, spec, self.populate_candidate(spec, &id).boxed()).await?;
            Ok::<_, DockerError>((candidate, id))
        });
        let created = DockerError::gather(future::join_all(creating).await)?;
        match created.as_slice() {
            [(candidate @ Candidate { spec, deferred: Some(deferred), .. }, id)] => {
                awaited(caller, spec, self.prove(spec, deferred, id).boxed()).await?;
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
        let mut prober = Prober::new(self, &spec.probe, &started).await?;
        let proving = async {
            prober.wait(&spec.name, started.clone()).await?;
            self.attach_aliases(&started, aliases).await?;
            let attached = self.container(id).await?.ok_or_else(gone)?;
            let has_moved = aliases.keys().any(|network| !started.addresses(network).eq(attached.addresses(network)));
            if has_moved { prober.wait(&spec.name, attached).await } else { Ok(()) }
        };
        let proved = proving.await;
        prober.close().await;
        proved?;
        self.keep_running(&spec.name, &started, restart_policy.as_ref()).await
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

    async fn set_aside(&self, transaction: &str, position: usize, Candidate { predecessor, deferred, .. }: &Candidate) -> Result<(), DockerError> {
        let Some(planned @ Container { id, name, .. }) = predecessor else { return Ok(()) };
        let changed = || DockerError::InputChanged { resource: Resource::Container(name.clone()) };
        let setting = async {
            let former = self.container(id).await?.filter(|former| former.name == *name).ok_or_else(changed)?;
            let order = former.is_active().then_some(deferred.as_ref().map_or(Order::StopFirst, |_| Order::StartFirst));
            let aside = aside_name(&self.project, transaction, Role::Former(order), position, name);
            match order {
                Some(Order::StopFirst) if former.removes_itself() => {
                    match self.copy(&former, &aside_name(&self.project, transaction, Role::Copy, position, name), copied(&self.project, &former, transaction_id(name))?).boxed().await {
                        Err(refused) if matches!(refused.status(), Some(400 | 404)) => {
                            tracing::warn!(name, error = %Report::new(&refused), "no copy of a container that removes itself, so nothing of it is left if its successor fails");
                        }
                        copied => self.rename(&copied?, &aside).await?,
                    }
                    self.stop_and_remove(id).await
                }
                Some(Order::StopFirst) => {
                    self.rename(id, &aside).await?;
                    self.stop(id).await
                }
                Some(Order::StartFirst) | None => self.rename(id, &aside).await,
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
        let started = self.launch_or_renew(held, &held.name).await?;
        match self.wait_ready(spec, &started.id).await {
            Ok(()) => Ok(started.id),
            Err(failure) => DockerError::cleaned(Err(failure), self.stop(&started.id).await),
        }
    }
}

// --- [RETURNS]

impl ProjectClient {
    pub async fn start_again(&self, id: &str, restart: Option<&RestartPolicy>, patience: Duration) -> Result<Returned, DockerError> {
        let former = self.returning(id).await?;
        self.return_aliases(&former).await?;
        let started = self.launch_or_renew(&former, &former.name).await?;
        let probe = Probe::recorded(&self.project, &started)?;
        let returned = self.ready_within(&probe, started, patience).await?;
        let keeping = restart.filter(|_| returned.refusal.is_none()).map(|policy| self.keep_running(&returned.container.name, &returned.container, Some(policy)));
        OptionFuture::from(keeping).await.transpose()?;
        Ok(returned)
    }

    pub async fn relaunch(&self, id: &str) -> Result<Container, DockerError> {
        let former = self.returning(id).await?;
        self.launch_or_renew(&former, &former.name).await
    }

    pub(crate) async fn returning(&self, id: &str) -> Result<Container, DockerError> {
        let missing = || DockerError::missing(id);
        self.abandoned().await;
        let (replacements, held) = (self.read_replacements().await?, self.current(id).await?.ok_or_else(missing)?);
        let name = replacements.iter().flat_map(Replacement::records).find(|record| record.id == held.id).map_or(&held.name, |record| &record.name).clone();
        self.recover_each(|replacement| matches!(replacement.stage, Stage::Begun(_)) && replacement.concerns(&name)).await?;
        self.rejoined(&self.current(id).await?.ok_or_else(missing)?.id).await?.ok_or_else(missing)
    }

    pub(crate) async fn launch_or_renew(&self, former: &Container, name: &str) -> Result<Container, DockerError> {
        const DRAWS: usize = 3;
        let drawn = former.drawn_ports(&self.project.namespace).collect::<BTreeSet<_>>();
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
            started = Some(self.renew(&former.id, name, &taken).await);
        }
    }

    async fn renew(&self, former: &str, name: &str, taken: &BTreeSet<NonZero<u16>>) -> Result<String, DockerError> {
        let (client, name, taken) = (self.clone(), name.to_owned(), taken.clone());
        let former = self.container(former).await?.ok_or_else(|| DockerError::missing(former))?;
        let renewing = async move {
            let (project, transaction) = (&client.project, transaction_id(&name));
            let body = client.redrawn(&former, transaction.clone(), &taken).await?;
            let exchanging = async {
                let id = client.copy(&former, &aside_name(project, &transaction, Role::Incoming, 0, &name), body).await?;
                client.launch(&id).await?;
                let succeeded = client.read_replacements().await?.into_iter().find(|replacement| replacement.successors.iter().any(|record| record.id == former.id));
                OptionFuture::from(succeeded.map(async |replacement| client.complete(&replacement).await)).await.transpose()?;
                let aside = (former.name == name).then(|| aside_name(project, &transaction, Role::Former(None), 0, &name));
                OptionFuture::from(aside.map(async |aside| client.rename(&former.id, &aside).await)).await.transpose()?;
                client.rename(&id, &name).await.map(|()| id)
            };
            match exchanging.await {
                Ok(id) => {
                    tracing::warn!(name, former = former.id, container = id, taken = %taken.iter().format(", "), "a container runs again as its copy, with another number for each host port in use");
                    client.stop_and_remove(&former.id).await.map(|()| id)
                }
                Err(failure) => Err(failure.beside(client.settle_own(&transaction, Handover::RollBack).await.err())),
            }
        };
        self.finishing(Box::pin(renewing)).await
    }

    async fn redrawn(&self, former: &Container, transaction: String, taken: &BTreeSet<NonZero<u16>>) -> Result<ContainerCreateBody, DockerError> {
        let (namespace, mut body) = (&self.project.namespace, copied(&self.project, former, transaction)?);
        let bindings = body.host_config.iter_mut().flat_map(|host| host.port_bindings.iter_mut().flat_map(HashMap::values_mut)).flatten().flatten();
        let is_taken = |binding: &&mut PortBinding| binding.host_port.as_deref().and_then(|port| port.parse::<NonZero<u16>>().ok()).is_some_and(|port| taken.contains(&port));
        bindings.filter(is_taken).for_each(|binding| binding.host_port = None);
        let drawn = self.assign_ports(body.host_config.as_mut()).await?;
        let kept = former.drawn_ports(namespace).filter(|port| !taken.contains(port));
        body.labels.get_or_insert_default().extend(namespace.drawn(drawn.into_iter().chain(kept)));
        Ok(body)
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
