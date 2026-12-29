use core::{num::NonZero, pin::Pin};
use std::collections::{BTreeSet, HashMap};
use std::{error::Report, io, path::Path};

use bollard::container::LogOutput;
use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, Network};
use bollard::query_parameters::{CreateContainerOptions, ListNetworksOptions};
use futures::{StreamExt, future};
use nonempty_collections::NEVec;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, Lines};
use tokio_util::io::StreamReader;
use validated::Validated;
use zirbana_registry::sha256;

use crate::containers::{id_of, labels, summary_id};
use crate::errors::{Conflict, ConflictOwner, DockerError, combine_failures};
use crate::projects::{Label, Namespace, Project, filters, run_bounded};
use crate::{client::Docker, client::hosts::SYSTEM_SOCKET, containers::exec::Attached, containers::health::NotReady, containers::temporary::IMAGES};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scope<'scope> {
    pub namespace: &'scope Namespace,
    pub home: &'scope str,
    pub engine: &'scope str,
    pub session: Option<&'scope str>,
}

impl Scope<'_> {
    fn labels(&self) -> impl Iterator<Item = (Label, &str)> {
        [(Label::Home, Some(self.home)), (Label::Engine, Some(self.engine)), (Label::Session, self.session)].into_iter().filter_map(|(label, value)| Some((label, value?)))
    }

    fn dependents_first(&self) -> [HashMap<String, Vec<String>>; 2] {
        let stated = self.labels().map(|(label, value)| format!("{}={value}", self.namespace.key(label)));
        let every = stated.chain([self.namespace.key(Label::Session)]).collect::<Vec<_>>();
        let managed = every.iter().cloned().chain([self.namespace.key(Label::Manager)]).collect();
        [managed, every].map(|labels| filters("label", labels))
    }

    fn reaper_name(&self) -> Result<String, DockerError> {
        let [_, every] = self.dependents_first();
        Ok(format!("{}.reaper.{}", self.namespace, sha256(&serde_json::to_vec(&every)?).digest()))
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
        for filter in filters {
            self.input.write_all(format!("{}\n", serde_json::to_string(&filter)?).as_bytes()).await?;
            self.input.flush().await?;
            self.read_status().await?;
        }
        Ok(())
    }

    async fn read_status(&mut self) -> Result<(), DockerError> {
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
            if let Err(lost) = self.read_status().await {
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
        match self.start_reaper(host, scope).await {
            Err(refused) if host != standard => {
                tracing::info!(socket = %host.display(), error = %Report::new(refused), "no reaper runs behind this socket, so the engine's standard one is tried");
                self.start_reaper(standard, scope).await
            }
            started => started,
        }
    }

    async fn start_reaper(&self, socket: &Path, scope: Scope<'_>) -> Result<Reaper, DockerError> {
        let name = scope.reaper_name()?;
        let labels = scope.namespace.keyed(Scope { session: scope.session.or(Some(&name)), ..scope }.labels()).collect();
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
        let Attached { id, input, output } = self.start_attached(CreateContainerOptions { name: Some(name.clone()), ..CreateContainerOptions::default() }, body).await?;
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
        let held = filters("label", vec![format!("{}={home}", namespace.key(Label::Home)), namespace.key(Label::Engine), namespace.key(Label::Session)]);
        let (containers, networks, volumes) = future::join3(self.containers(held.clone()), self.networks(held.clone()), self.volumes(held)).await;
        let listed = Validated::from(containers).map3(Validated::from(networks), Validated::from(volumes), |containers, networks, volumes| {
            let labels =
                containers.iter().map(|container| container.labels.as_ref()).chain(networks.iter().map(|network| network.labels.as_ref())).chain(volumes.iter().map(|volume| Some(&volume.labels)));
            labels.filter_map(|labels| namespace.value(labels, Label::Engine)).map(str::to_owned).collect()
        });
        listed.ok()
    }

    pub async fn remove_scope(&self, scope: Scope<'_>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        let name = scope.reaper_name()?;
        if let Some(held) = self.container(&name).await?
            && scope.labels().all(|(label, value)| scope.namespace.value(labels(&held), label) == Some(value))
            && scope.namespace.value(labels(&held), Label::Session) == Some(scope.session.unwrap_or(&name))
        {
            self.stop_and_remove(id_of(&held)?).await?;
        }
        let [managed, every] = scope.dependents_first();
        self.remove_containers(managed, bound).await.unwrap_or_else(|failures| {
            tracing::warn!(error = %Report::new(failures.first()), "a dependent container did not end first, so it ends with the others");
        });
        let containers = self.remove_containers(every.clone(), bound).await;
        let (networks, volumes) = future::join(self.remove_networks(every.clone(), bound), self.remove_volumes(every, bound)).await;
        combine_failures([containers, networks, volumes].into_iter().filter_map(Result::err).flatten().collect())
    }

    async fn remove_containers(&self, filter: HashMap<String, Vec<String>>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        let listed = self.containers(filter).await?;
        run_bounded(listed.iter().map(async |held| self.stop_and_remove(summary_id(held)?).await).collect(), bound).await.map(drop)
    }

    async fn remove_networks(&self, filter: HashMap<String, Vec<String>>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        let listed = self.networks(filter).await?;
        let named = listed.iter().filter_map(|held| held.name.as_deref().zip(held.id.as_deref()));
        run_bounded(named.map(async |(name, id)| unless_used(name, self.remove_network(name, id).await)).collect(), bound).await.map(drop)
    }

    async fn remove_volumes(&self, filter: HashMap<String, Vec<String>>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        let listed = self.volumes(filter).await?;
        run_bounded(listed.iter().map(async |held| unless_used(&held.name, self.remove_observed_volume(held).await)).collect(), bound).await.map(drop)
    }
}

fn unless_used(name: &str, removed: Result<(), DockerError>) -> Result<(), DockerError> {
    match removed {
        Err(used) if matches!(used, DockerError::Conflict(_)) || used.status() == Some(409) => {
            tracing::warn!(name, used = %Report::new(used), "a network or volume of an ended scope stays while other containers use it");
            Ok(())
        }
        removed => removed,
    }
}

// --- [PROJECTS]

impl Docker {
    pub async fn remove_owned(&self, project: &Project, id: &str) -> Result<(), DockerError> {
        match self.container(id).await? {
            None => Ok(()),
            Some(held) if is_durable(project, labels(&held)) => self.stop_and_remove(id_of(&held)?).await,
            Some(held) => Err(Conflict { name: id.to_owned(), owner: ConflictOwner::Container(held.id) }.into()),
        }
    }

    pub async fn remove_owned_network(&self, project: &Project, id: &str) -> Result<(), DockerError> {
        match self.network(id).await? {
            None => Ok(()),
            Some(held) if is_durable(project, held.labels.as_ref()) => self.remove_network(held.name.as_deref().unwrap_or(id), held.id.as_deref().ok_or_else(|| DockerError::missing(id))?).await,
            Some(held) => Err(Conflict { name: id.to_owned(), owner: ConflictOwner::Network(held.id) }.into()),
        }
    }

    pub async fn remove_each(&self, project: &Project, ids: impl IntoIterator<Item = &str>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        run_bounded(ids.into_iter().map(|id| self.remove_owned(project, id)).collect(), bound).await.map(drop)
    }
}

fn is_durable(project: &Project, labels: Option<&HashMap<String, String>>) -> bool { project.owner.is_none() && project.matches(labels) }
