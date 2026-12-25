use core::iter;
use core::num::NonZero;
use core::pin::Pin;
use std::collections::{BTreeSet, HashMap};
use std::error::Report;
use std::io;
use std::path::Path;

use bollard::container::LogOutput;
use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, Network, Volume};
use bollard::query_parameters::{CreateContainerOptions, ListNetworksOptions};
use futures::{StreamExt, TryFutureExt, future};
use hmac_sha256::Hash;
use nonempty_collections::NEVec;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, Lines};
use tokio_util::io::StreamReader;
use validated::Validated;

use crate::client::Docker;
use crate::client::hosts::SYSTEM_SOCKET;
use crate::containers::exec::Attached;
use crate::containers::health::NotReady;
use crate::containers::helpers::IMAGES;
use crate::containers::{labels, summary_id};
use crate::errors::{Conflict, ConflictOwner, DockerError, all};
use crate::projects::{Label, Namespace, Project, each, filters};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scope<'scope> {
    pub namespace: &'scope Namespace,
    pub home: &'scope str,
    pub engine: &'scope str,
    pub session: Option<&'scope str>,
    pub project: Option<&'scope str>,
}

impl Scope<'_> {
    fn stated(&self) -> impl Iterator<Item = (Label, &str)> {
        [(Label::Home, Some(self.home)), (Label::Engine, Some(self.engine)), (Label::Session, self.session), (Label::Project, self.project)]
            .into_iter()
            .filter_map(|(label, value)| Some((label, value?)))
    }

    fn filter(&self, present: Option<Label>) -> HashMap<String, Vec<String>> {
        let stated = self.stated().map(|(label, value)| format!("{}={value}", self.namespace.key(label)));
        let present = iter::once(Label::Session).chain(present).map(|label| self.namespace.key(label));
        filters("label", stated.chain(present).collect())
    }

    fn dependents_first(&self) -> [HashMap<String, Vec<String>>; 2] { [Some(Label::Manager), None].map(|present| self.filter(present)) }

    fn reaper_name(&self) -> Result<String, DockerError> {
        let filter = serde_json::to_vec(&self.filter(None))?;
        Ok(format!("{}.reaper.{}", self.namespace, hex::encode(Hash::hash(&filter))))
    }
}

#[derive(derive_more::Debug)]
pub struct Reaper {
    name: String,
    #[debug(skip)]
    input: Pin<Box<dyn AsyncWrite + Send>>,
    #[debug(skip)]
    answers: Lines<Pin<Box<dyn AsyncBufRead + Send>>>,
}

impl Reaper {
    async fn hold(&mut self, filters: [HashMap<String, Vec<String>>; 2]) -> Result<(), DockerError> {
        let lines = filters.iter().map(|filter| serde_json::to_string(filter).map(|line| line + "\n")).collect::<Result<String, _>>()?;
        self.input.write_all(lines.as_bytes()).await?;
        self.input.flush().await?;
        for _ in filters {
            self.answered().await?;
        }
        Ok(())
    }

    async fn answered(&mut self) -> Result<(), DockerError> {
        let unready = |reason| DockerError::NotReady { name: self.name.clone(), reason };
        match self.answers.next_line().await?.map(|answer| answer.parse()) {
            Some(Ok(0)) => Ok(()),
            Some(Ok(status)) => Err(unready(NotReady::Failed { command: "curl".to_owned(), status, output: None })),
            Some(Err(source)) => Err(DockerError::malformed(format!("answer of container {}", self.name), source)),
            None => Err(unready(NotReady::Exited)),
        }
    }

    pub async fn lost(&mut self) -> DockerError {
        loop {
            if let Err(lost) = self.answered().await {
                break lost;
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REAPER]

impl Docker {
    pub async fn reaper(&self, scope: Scope<'_>) -> Result<Reaper, DockerError> {
        let (host, standard) = (self.host().engine_socket(), Path::new(SYSTEM_SOCKET));
        match self.reaper_behind(host, scope).await {
            Err(refused) if host != standard => {
                tracing::info!(socket = %host.display(), error = %Report::new(refused), "no reaper runs behind this socket, so the engine's standard one is tried");
                self.reaper_behind(standard, scope).await
            }
            started => started,
        }
    }

    async fn reaper_behind(&self, socket: &Path, scope: Scope<'_>) -> Result<Reaper, DockerError> {
        let name = scope.reaper_name()?;
        let labels = scope.namespace.keyed(Scope { session: scope.session.or(Some(&name)), ..scope }.stated()).collect();
        let image = self.acquire(&IMAGES.curl, None).await?.id.to_string();
        let socket = Mount { typ: Some(MountType::BIND), source: Some(socket.display().to_string()), target: Some(SYSTEM_SOCKET.to_owned()), ..Mount::default() };
        let body = ContainerCreateBody {
            image: Some(image),
            user: Some("0".to_owned()),
            entrypoint: Some(["sh", "-c", include_str!("reaper.sh")].map(str::to_owned).into()),
            labels: Some(labels),
            host_config: Some(HostConfig { network_mode: Some("none".to_owned()), mounts: Some(vec![socket]), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let Attached { id, input, output } = self.start_held(CreateContainerOptions { name: Some(name.clone()), ..CreateContainerOptions::default() }, body).await?;
        let frames = output.map(|frame| frame.map(LogOutput::into_bytes).map_err(io::Error::other));
        let answers = (Box::pin(StreamReader::new(frames)) as Pin<Box<dyn AsyncBufRead + Send>>).lines();
        let mut reaper = Reaper { name, input, answers };
        match reaper.hold(scope.dependents_first()).await {
            Ok(()) => Ok(reaper),
            Err(failure) => DockerError::cleaned(Err(failure), self.remove(&id).await),
        }
    }
}

// --- [SCOPES]

impl Docker {
    async fn networks(&self, filters: HashMap<String, Vec<String>>) -> Result<Vec<Network>, DockerError> { Ok(self.api().list_networks(Some(ListNetworksOptions { filters: Some(filters) })).await?) }

    pub async fn engines(&self, namespace: &Namespace, home: &str) -> Result<BTreeSet<String>, NEVec<DockerError>> {
        let held = filters("label", vec![format!("{}={home}", namespace.key(Label::Home)), namespace.key(Label::Engine)]);
        let containers = self.containers(held.clone()).map_ok(|held| held.into_iter().filter_map(|held| held.labels).collect::<Vec<_>>());
        let networks = self.networks(held.clone()).map_ok(|held| held.into_iter().filter_map(|held| held.labels).collect::<Vec<_>>());
        let volumes = self.volumes(held.clone()).map_ok(|held| held.into_iter().map(|held| held.labels).collect::<Vec<_>>());
        let listed = <[_; 3]>::from(future::join3(containers, networks, volumes).await).into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
        Ok(listed.iter().flatten().filter_map(|labels| namespace.value(Some(labels), Label::Engine)).map(str::to_owned).collect())
    }

    pub async fn remove_scope(&self, scope: Scope<'_>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        self.stop_and_remove(&scope.reaper_name()?).await?;
        let [managed, every] = scope.dependents_first();
        self.remove_containers(managed, bound).await.unwrap_or_else(|failures| {
            tracing::warn!(error = %Report::new(failures.first()), "a dependent container did not end first, so it ends with the others");
        });
        let containers = self.remove_containers(every.clone(), bound).await;
        let (networks, volumes) = future::join(self.remove_networks(every.clone(), bound), self.remove_volumes(every, bound)).await;
        all([containers, networks, volumes].into_iter().filter_map(Result::err).flatten().collect())
    }

    async fn remove_containers(&self, filter: HashMap<String, Vec<String>>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        let held = self.containers(filter).await?;
        each(held.iter().map(async |held| self.stop_and_remove(summary_id(held)?).await).collect(), bound).await.map(drop)
    }

    async fn remove_networks(&self, filter: HashMap<String, Vec<String>>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        let held = self.networks(filter).await?;
        let remove = async |held: &Network| {
            let name = held.name.as_deref().unwrap_or_default();
            let id = held.id.as_deref().ok_or_else(|| DockerError::missing(format!("ID of network {name}")))?;
            match self.remove_network(id).await {
                Err(used @ DockerError::Conflict(_)) => {
                    tracing::warn!(network = name, %used, "a network of an ended scope stays while other containers use it");
                    Ok(())
                }
                removed => removed,
            }
        };
        each(held.iter().map(remove).collect(), bound).await.map(drop)
    }

    async fn remove_volumes(&self, filter: HashMap<String, Vec<String>>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        let held = self.volumes(filter).await?;
        let remove = async |held: &Volume| match self.remove_volume(&held.name).await {
            Err(used) if used.status() == Some(409) => {
                tracing::warn!(volume = held.name, used = %Report::new(used), "a volume of an ended scope stays while other containers use it");
                Ok(())
            }
            removed => removed,
        };
        each(held.iter().map(remove).collect(), bound).await.map(drop)
    }
}

// --- [PROJECTS]

impl Docker {
    pub async fn remove_owned(&self, project: &Project, id: &str) -> Result<(), DockerError> {
        let Some(held) = self.container(id).await? else { return Ok(()) };
        let owned = is_durable(project, id, held.id.as_ref(), labels(&held));
        owned.ok_or_else(|| Conflict { name: id.to_owned(), owner: ConflictOwner::Container(held.id) })?;
        self.stop_and_remove(id).await
    }

    pub async fn remove_owned_network(&self, project: &Project, id: &str) -> Result<(), DockerError> {
        let Some(held) = self.network(id).await? else { return Ok(()) };
        let owned = is_durable(project, id, held.id.as_ref(), held.labels.as_ref());
        owned.ok_or_else(|| Conflict { name: id.to_owned(), owner: ConflictOwner::Network(held.id) })?;
        self.remove_network(id).await
    }

    pub async fn remove_each(&self, project: &Project, ids: impl IntoIterator<Item = &str>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        each(ids.into_iter().map(|id| self.remove_owned(project, id)).collect(), bound).await.map(drop)
    }
}

fn is_durable(project: &Project, id: &str, held: Option<&String>, labels: Option<&HashMap<String, String>>) -> bool {
    held.is_some_and(|held| held == id) && project.owns(labels) && project.namespace.value(labels, Label::Session).is_none()
}
