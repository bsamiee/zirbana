use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, HashMap};
use std::error::Report;

use backon::{ConstantBuilder, Retryable};
use bollard::container::StartContainerResult;
use bollard::models::{ContainerCreateBody, ContainerInspectResponse, ContainerUpdateBody, EndpointSettings, RestartPolicy, RestartPolicyNameEnum};
use futures::future::{self, OptionFuture};
use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::{NEBTreeMap, NEVec, NonEmptyIterator};
use tokio_util::sync::CancellationToken;
use validated::Validated;

use super::records::{Former, Receipt, Role, aside_name, transaction_id};
use super::storage::inherit_storage;
use super::{Handover, Member, Replacement, Request, Retention, Succession, joined};
use crate::containers::health::{NotReady, ended};
use crate::containers::ports::requested;
use crate::containers::{ContainerSpec, auto_removes, has_restarted, id_of, is_active, is_running, labels, name_of};
use crate::errors::{Conflict, ConflictOwner, DockerError};
use crate::projects::{Label, Project, plan::Resource};
use crate::{client::Docker, networks::aliased};

// --- [TYPES] ---------------------------------------------------------------------------

struct Candidate {
    spec: ContainerSpec,
    body: ContainerCreateBody,
    predecessor: Option<ContainerInspectResponse>,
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

enum Installation {
    Ready(Vec<String>),
    Failed(NEVec<DockerError>),
    Abandoned(NEVec<DockerError>),
}

impl Installation {
    fn new(installed: Result<Vec<String>, NEVec<DockerError>>, abandoned: &CancellationToken) -> Self {
        match installed {
            Ok(ids) => Self::Ready(ids),
            Err(failures) if abandoned.is_cancelled() => Self::Abandoned(failures),
            Err(failures) => Self::Failed(failures),
        }
    }

    const fn handover(&self, retention: Retention) -> Handover {
        match self {
            Self::Ready(_) => retention.handover(),
            Self::Failed(_) | Self::Abandoned(_) => Handover::RollBack,
        }
    }

    fn settled(self, settled: Result<(), NEVec<DockerError>>) -> Result<Vec<String>, NEVec<DockerError>> {
        match self {
            Self::Ready(ids) => settled.map(|()| ids),
            Self::Failed(failures) => Err(joined(failures, settled)),
            Self::Abandoned(failures) => {
                let failures = joined(failures, settled);
                let causes = failures.iter().map(|failure| Report::new(failure).to_string()).collect::<Vec<_>>();
                tracing::warn!(?causes, "went back to the earlier containers, as nobody waits for their replacement");
                Err(failures)
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PREPARATION]

impl Docker {
    pub(in crate::projects) async fn replace(&self, members: NEVec<Member>) -> Result<Vec<String>, NEVec<DockerError>> {
        match members.as_ref().as_slice() {
            [Member { spec, predecessor: None, .. }]
                if spec.uploads.is_empty() && spec.revision.is_none() && spec.retention == Retention::Remove && requested(spec.body.host_config.as_ref()).all(|published| published.port.is_some()) =>
            {
                let (body, storage) = self.container_body(spec).await?;
                let id = self.create_named(spec, &spec.name, inherit_storage(spec, body, &storage, &[], &[])?).await?;
                self.start(spec, &id).await?;
                Ok(vec![id])
            }
            replacing => {
                let is_declared = |port: NonZero<u16>| replacing.iter().flat_map(|member| requested(member.spec.body.host_config.as_ref())).any(|published| published.port == Some(port));
                let is_lost = |failure: &DockerError| matches!(failure, DockerError::PortAllocated { port, .. } if !is_declared(*port));
                let attempts = ConstantBuilder::default().with_delay(Duration::ZERO).with_max_times(2);
                let attempt = || Box::pin(self.replace_once(members.clone()));
                attempt.retry(attempts).when(|failures: &NEVec<DockerError>| failures.iter().all(is_lost)).await
            }
        }
    }

    async fn replace_once(&self, members: NEVec<Member>) -> Result<Vec<String>, NEVec<DockerError>> {
        let project = members.first().spec.project.clone();
        let is_concerned = |replacement: &Replacement| members.iter().any(|member| member.spec.names().any(|name| replacement.concerns(name)));
        let unfinished = async || Ok::<_, DockerError>(self.replacements_of(&project).await?.into_iter().filter(is_concerned).collect::<Vec<_>>());
        match unfinished().await? {
            settled if settled.is_empty() => (),
            resuming => {
                self.settle_each(&project, resuming.into_iter().map(|replacement| (replacement, Request::Recover)).collect()).await?;
                unfinished().await?.first().map_or(Ok(()), |kept| Err(kept.conflict(ConflictOwner::Replacement)))?;
            }
        }

        let retention = members.nonempty_iter().map(|member| member.spec.retention).max();
        let transaction = transaction_id(&members.first().spec.name);
        let is_alone = members.len() == NonZero::<usize>::MIN;
        let preparing = members.into_iter().enumerate().map(|(position, member)| {
            let receipt = Receipt { transaction: transaction.clone(), position, retention, predecessor: None };
            self.prepare_candidate(member, is_alone, receipt)
        });
        let candidates = future::join_all(preparing).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;

        let (docker, owner, abandoned) = (self.clone(), project.clone(), CancellationToken::new());
        let _caller = abandoned.clone().drop_guard();
        let effect = async move {
            let installation = Installation::new(docker.install(&owner, &transaction, candidates, &abandoned).await, &abandoned);
            let settled = match installation.handover(retention) {
                Handover::Keep => Ok(()),
                handover => docker.settle_own(&owner, &transaction, handover).await,
            };
            installation.settled(settled)
        };
        self.completing(&project, effect).await
    }

    async fn prepare_candidate(&self, Member { spec, predecessor, .. }: Member, is_alone: bool, receipt: Receipt) -> Result<Candidate, DockerError> {
        let (predecessor, requested) = future::join(self.predecessor(&spec, predecessor.as_deref()), self.container_body(&spec)).await;
        let (predecessor, (body, storage)) = (predecessor?, requested?);
        let mounted = predecessor.as_ref().and_then(|predecessor| predecessor.mounts.as_deref()).unwrap_or_default();
        let archived = match (&spec.revision, mounted) {
            (Some(revision), [_, ..]) => revision.files().await?,
            (Some(_) | None, _) => Vec::new(),
        };
        let mut body = inherit_storage(&spec, body, &storage, mounted, &archived)?;
        let succession = Succession::new((is_alone && spec.started).then_some(&body), predecessor.as_ref());
        let is_admitted = predecessor.as_ref().is_none_or(|predecessor| receipt.retention.admits(succession, predecessor));
        is_admitted.ok_or_else(|| DockerError::Unretainable { name: spec.name.clone() })?;
        let deferred = (succession == Succession::Beside).then(|| DeferredSettings::take(&mut body));
        let former = predecessor.as_ref().map(|predecessor| Ok::<_, DockerError>(Former { id: id_of(predecessor)?.to_owned(), aliases: aliased(predecessor) })).transpose()?;
        let receipt = serde_json::to_string(&Receipt { predecessor: former, ..receipt })?;
        body.labels.get_or_insert_default().extend(spec.project.namespace.keyed([(Label::Replacement, receipt)]));
        Ok(Candidate { spec, body, predecessor, deferred })
    }

    async fn predecessor(&self, spec: &ContainerSpec, expected: Option<&str>) -> Result<Option<ContainerInspectResponse>, DockerError> {
        let (current, previous) = future::join(self.container(&spec.name), OptionFuture::from(expected.map(|id| self.container(id)))).await;
        let (current, planned) = (current?, previous.transpose()?.flatten());
        let changed = || DockerError::InputChanged { resource: Resource::Container(spec.name.clone()) };
        planned.as_ref().is_none_or(|planned| planned.id.as_deref() == expected).ok_or_else(changed)?;
        let owner = [&current, &planned].into_iter().flatten().find_map(|container| spec.project.conflict(labels(container), ConflictOwner::Container(container.id.clone())));
        owner.map_or(Ok(()), |owner| Err(Conflict { name: spec.name.clone(), owner }))?;
        let is_expected = current.is_none_or(|current| planned.as_ref().is_some_and(|planned| planned.id == current.id))
            && planned.as_ref().is_none_or(|planned| spec.names().any(|name| name_of(planned) == Some(name.as_str())));
        is_expected.then_some(planned).ok_or_else(changed)
    }
}

fn ends_when_stopped(container: &ContainerInspectResponse) -> bool { is_active(container) && auto_removes(container.host_config.as_ref()) }

// --- [INSTALLATION]

impl Docker {
    async fn install(&self, project: &Project, transaction: &str, candidates: Vec<Candidate>, abandoned: &CancellationToken) -> Result<Vec<String>, NEVec<DockerError>> {
        let creating = candidates.into_iter().enumerate().map(async |(position, candidate)| {
            let spec = &candidate.spec;
            (!abandoned.is_cancelled()).ok_or_else(|| cancelled(spec))?;
            let incoming = aside_name(project, transaction, Role::Incoming, position, &spec.name);
            let id = Box::pin(self.create_named(spec, &incoming, candidate.body.clone())).await?;
            awaited(abandoned, spec, self.populate_candidate(spec, &id)).await?;
            Ok::<_, DockerError>((candidate, id))
        });
        let created = future::join_all(creating).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
        match created.as_slice() {
            [(candidate @ Candidate { spec, deferred: Some(deferred), .. }, id)] => {
                awaited(abandoned, spec, self.prove(spec, deferred, id)).await?;
                self.set_aside(project, transaction, 0, candidate).await?;
            }
            in_turn => {
                for (position, (candidate, _)) in in_turn.iter().enumerate().rev() {
                    self.set_aside(project, transaction, position, candidate).await?;
                }
                for (Candidate { spec, .. }, id) in in_turn {
                    awaited(abandoned, spec, self.start(spec, id)).await?;
                }
            }
        }
        self.rename_each(&created.iter().map(|(Candidate { spec, .. }, id)| (id.as_str(), spec.name.clone())).collect::<Vec<_>>()).await?;
        Ok(created.into_iter().map(|(_, id)| id).collect())
    }

    async fn populate_candidate(&self, spec: &ContainerSpec, id: &str) -> Result<(), DockerError> {
        let exclusive = spec.uploads.iter().filter(|upload| upload.exclusive);
        stream::iter(exclusive)
            .then(async |upload| self.file_status(id, &upload.path).await?.is_none().ok_or_else(|| DockerError::Occupied { name: spec.name.clone(), path: upload.path.clone(), holder: "image" }))
            .try_collect::<()>()
            .await?;
        self.populate(spec, id).await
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
            Some(successor) if !is_running(&successor) => ended(&successor),
            Some(successor) if !has_restarted(&successor)? => return Ok(()),
            Some(_) | None => NotReady::Exited,
        };
        Err(DockerError::NotReady { name: spec.name.clone(), reason })
    }

    async fn set_aside(&self, project: &Project, transaction: &str, position: usize, Candidate { spec, predecessor, deferred, .. }: &Candidate) -> Result<(), DockerError> {
        let Some(planned) = predecessor else { return Ok(()) };
        let (id, name) = (id_of(planned)?, name_of(planned).unwrap_or_default());
        let current = self.container(id).await?;
        let former = match &current {
            Some(former) if name_of(former) == Some(name) => former,
            None if ends_when_stopped(planned) => return Ok(()),
            Some(_) | None => return Err(DockerError::InputChanged { resource: Resource::Container(name.to_owned()) }),
        };
        let role = match deferred {
            _ if !is_active(former) => Role::Stopped,
            Some(_) => Role::Serving,
            None => Role::Interrupted,
        };
        let (aside, copying) = (aside_name(project, transaction, role, position, name), aside_name(project, transaction, Role::Copy, position, name));
        match (deferred, ends_when_stopped(former)) {
            (Some(_), true) => match self.rename(id, &aside).await {
                Err(ended) if ended.status() == Some(404) => Ok(()),
                renamed => renamed,
            },
            (Some(_), false) => self.rename(id, &aside).await,
            (None, true) => {
                match Box::pin(self.copy(spec, former, &copying)).await {
                    Err(refused) if matches!(refused.status(), Some(400 | 404)) => {
                        tracing::warn!(name, error = %Report::new(&refused), "no copy of a container that removes itself, so nothing of it is left if its successor fails");
                    }
                    copied => self.rename(&copied?, &aside).await?,
                }
                self.stop_and_remove(id).await
            }
            (None, false) => {
                self.rename(id, &aside).await?;
                self.stop(id).await
            }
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
