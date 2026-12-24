use core::fmt;
use core::num::NonZero;
use core::pin::Pin;
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::Path;

use bollard::container::LogOutput;
use bollard::models::{ContainerCreateBody, ContainerSummary, HostConfig, Mount, MountType, Network, Volume};
use bollard::query_parameters::{CreateContainerOptions, ListNetworksOptions, RemoveVolumeOptions};
use futures::{StreamExt, future};
use hmac_sha256::Hash;
use nonempty_collections::NEVec;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, Lines};
use tokio_util::io::StreamReader;
use validated::Validated;

use crate::client::hosts::SYSTEM_SOCKET;
use crate::client::{Docker, joined};
use crate::containers::connections::probe_image;
use crate::containers::exec::Attached;
use crate::containers::health::NotReady;
use crate::containers::{labels, summary_id};
use crate::errors::{Conflict, ConflictOwner, DockerError, all, found};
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

    fn filter(&self) -> HashMap<String, Vec<String>> {
        let stated = self.stated().map(|(label, value)| format!("{}={value}", self.namespace.key(label)));
        filters("label", stated.chain(self.session.is_none().then(|| self.namespace.key(Label::Session))).collect())
    }

    fn holds(&self, labels: Option<&HashMap<String, String>>) -> bool {
        self.namespace.value(labels, Label::Session).is_some() && self.stated().all(|(label, value)| self.namespace.value(labels, label) == Some(value))
    }
}

pub struct Reaper {
    name: String,
    input: Pin<Box<dyn AsyncWrite + Send>>,
    answers: Lines<Pin<Box<dyn AsyncBufRead + Send>>>,
}

impl fmt::Debug for Reaper {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Reaper").field("name", &self.name).finish_non_exhaustive() }
}

impl Reaper {
    async fn answered(&mut self) -> Result<(), DockerError> {
        let unready = |reason| DockerError::NotReady { name: self.name.clone(), reason };
        match self.answers.next_line().await?.map(|answer| answer.parse()) {
            Some(Ok(0)) => Ok(()),
            Some(Ok(status)) => Err(unready(NotReady::Failed { command: "curl".to_owned(), status, output: None })),
            Some(Err(source)) => Err(DockerError::malformed(format!("answer of container {}", self.name), source)),
            None => Err(unready(NotReady::Exited)),
        }
    }

    pub async fn lost(mut self) -> DockerError {
        loop {
            if let Err(lost) = self.answered().await {
                break lost;
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn reaper(&self, scope: Scope<'_>) -> Result<Reaper, DockerError> {
        let filter = serde_json::to_string(&scope.filter())?;
        let name = format!("{}.reaper.{}", scope.namespace, hex::encode(Hash::hash(filter.as_bytes())));
        let labels = Scope { session: scope.session.or(Some(&name)), ..scope }.stated().map(|(label, value)| (scope.namespace.key(label), value.to_owned())).collect::<HashMap<_, _>>();
        let image = joined(tokio::task::spawn_blocking(probe_image).await)??;
        let image = self.acquire(&image, None).await?.id.to_string();
        let start = async |socket: &Path| {
            let socket = Mount { typ: Some(MountType::BIND), source: Some(socket.display().to_string()), target: Some(SYSTEM_SOCKET.to_owned()), ..Mount::default() };
            let body = ContainerCreateBody {
                image: Some(image.clone()),
                user: Some("0".to_owned()),
                entrypoint: Some(["sh", "-c", include_str!("reaper.sh")].map(str::to_owned).into()),
                labels: Some(labels.clone()),
                host_config: Some(HostConfig { network_mode: Some("none".to_owned()), mounts: Some(vec![socket]), ..HostConfig::default() }),
                ..ContainerCreateBody::default()
            };
            let Attached { id, input, output } = self.start_held(CreateContainerOptions { name: Some(name.clone()), ..CreateContainerOptions::default() }, body).await?;
            let frames = output.map(|frame| frame.map(LogOutput::into_bytes).map_err(io::Error::other));
            let answers = (Box::pin(StreamReader::new(frames)) as Pin<Box<dyn AsyncBufRead + Send>>).lines();
            let mut reaper = Reaper { name: name.clone(), input, answers };
            let held = async {
                reaper.input.write_all(format!("{filter}\n").as_bytes()).await?;
                reaper.answered().await
            };
            match held.await {
                Ok(()) => Ok(reaper),
                Err(failure) => DockerError::cleaned(Err(failure), self.remove(&id).await),
            }
        };
        let (reached, standard) = (self.host().engine_socket(), Path::new(SYSTEM_SOCKET));
        match start(reached).await {
            Err(refused) if reached != standard => start(standard).await.map_err(|_| refused),
            started => started,
        }
    }

    async fn resources(&self, filters: HashMap<String, Vec<String>>) -> Validated<(Vec<ContainerSummary>, Vec<Network>, Vec<Volume>), DockerError> {
        let networks = async { self.api().list_networks(Some(ListNetworksOptions { filters: Some(filters.clone()) })).await.map_err(DockerError::from) };
        let (containers, networks, volumes) = future::join3(self.containers(filters.clone()), networks, self.volumes(filters.clone())).await;
        Validated::from(containers).map3(Validated::from(networks), Validated::from(volumes), |containers, networks, volumes| (containers, networks, volumes))
    }

    pub async fn engines(&self, namespace: &Namespace, home: &str) -> Result<BTreeSet<String>, NEVec<DockerError>> {
        let labelled = filters("label", vec![format!("{}={home}", namespace.key(Label::Home))]);
        self.resources(labelled)
            .await
            .map(|(containers, networks, volumes)| {
                let labels = containers.into_iter().map(|held| held.labels).chain(networks.into_iter().map(|held| held.labels)).chain(volumes.into_iter().map(|held| Some(held.labels)));
                labels.filter_map(|labels| namespace.value(labels.as_ref(), Label::Engine).map(str::to_owned)).collect()
            })
            .ok()
    }

    pub async fn remove_owned(&self, project: &Project, id: &str) -> Result<(), DockerError> {
        let durable = |held: Option<&String>, labels| held.is_some_and(|held| held == id) && project.owns(labels) && project.label(labels, Label::Session).is_none();
        let (container, network) = future::join(self.container(id), self.network(id)).await;
        let owner = match (container?, network?) {
            (None, None) => return Ok(()),
            (Some(held), _) if durable(held.id.as_ref(), labels(&held)) => return self.stop_and_remove(id).await,
            (None, Some(held)) if durable(held.id.as_ref(), held.labels.as_ref()) => return self.remove_network(held.name.as_deref().unwrap_or(id), id).await,
            (Some(held), _) => ConflictOwner::Container(held.id),
            (None, Some(held)) => ConflictOwner::Network(held.id),
        };
        Err(Conflict { name: id.to_owned(), owner }.into())
    }

    pub async fn remove_scope(&self, scope: Scope<'_>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        let (containers, networks, volumes) = self.resources(scope.filter()).await.ok()?;
        let owned = containers.into_iter().filter(|held| scope.holds(held.labels.as_ref()));
        let groups: (Vec<_>, Vec<_>) = owned.partition(|held| scope.namespace.value(held.labels.as_ref(), Label::Manager).is_some());
        for group in <[_; 2]>::from(groups) {
            let ids = group.iter().map(|held| summary_id(held).map(str::to_owned)).collect::<Result<Vec<_>, _>>()?;
            each(ids.iter().map(|id| self.stop_and_remove(id)).collect(), bound).await?;
        }
        let networks = networks.into_iter().filter(|held| scope.holds(held.labels.as_ref())).filter_map(|held| held.id).collect::<Vec<_>>();
        let volumes = volumes.into_iter().filter(|held| scope.holds(Some(&held.labels))).map(|held| held.name);
        let remove_volume = async |name: String| match self.volume(&name).await? {
            Some(held) if scope.holds(Some(&held.labels)) => found(self.api().remove_volume(&name, None::<RemoveVolumeOptions>).await).map(drop),
            Some(_) | None => Ok(()),
        };
        let (networks, volumes) = future::join(each(networks.iter().map(|id| self.remove_network(id, id)).collect(), bound), each(volumes.map(remove_volume).collect(), bound)).await;
        all(networks.err().into_iter().chain(volumes.err()).flatten().collect())
    }
}
