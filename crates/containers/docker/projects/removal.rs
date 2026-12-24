use core::fmt;
use core::num::NonZero;
use core::pin::Pin;
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};
use std::io;

use bollard::container::{AttachContainerResults, LogOutput};
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, ContainerSummary, HostConfig, HostConfigLogConfig, Mount, MountType, Network, Volume};
use bollard::query_parameters::{AttachContainerOptions, CreateContainerOptions, ListNetworksOptions, RemoveVolumeOptions};
use futures::{StreamExt, future};
use nonempty_collections::NEVec;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, Lines};
use tokio::time::interval;
use tokio_util::io::StreamReader;
use validated::Validated;

use crate::client::Docker;
use crate::client::hosts::SYSTEM_SOCKET;
use crate::containers::connections::probe_image;
use crate::containers::health::NotReady;
use crate::containers::{labels, summary_id};
use crate::errors::{Conflict, ConflictOwner, DockerError, all, found};
use crate::projects::{Label, Namespace, Project, each, filters, warn};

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
    silence: Duration,
}

impl fmt::Debug for Reaper {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Reaper").field("name", &self.name).field("silence", &self.silence).finish_non_exhaustive() }
}

impl Reaper {
    async fn answered(name: &str, answers: &mut Lines<Pin<Box<dyn AsyncBufRead + Send>>>) -> Result<Option<()>, DockerError> {
        let reached = |answer: String| match answer.parse() {
            Ok(0) => Ok(()),
            Ok(status) => Err(DockerError::NotReady { name: name.to_owned(), reason: NotReady::Failed { command: "curl".to_owned(), status, output: None } }),
            Err(source) => Err(DockerError::malformed(format!("answer of container {name}"), source)),
        };
        answers.next_line().await?.map(reached).transpose()
    }

    pub async fn lost(self) -> Option<DockerError> {
        let Self { name, mut input, mut answers, silence } = self;
        let mut beats = interval(silence / 5);
        loop {
            let alive = tokio::select! {
                _ = beats.tick() => input.write_all(b"\n").await.map(Some).map_err(DockerError::from),
                answered = Self::answered(&name, &mut answers) => answered,
            };
            match alive {
                Ok(Some(())) => (),
                Ok(None) => break None,
                Err(lost) => break Some(lost),
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn reaper(&self, scope: Scope<'_>, name: &str, silence: Duration) -> Result<Reaper, DockerError> {
        let silence = Duration::from_secs(silence.as_secs().max(1));
        let session = (Label::Session, scope.session.unwrap_or(name));
        let labels = scope.stated().filter(|(label, _)| *label != Label::Session).chain([session]).map(|(label, value)| (scope.namespace.key(label), value.to_owned()));
        let socket = Mount { typ: Some(MountType::BIND), source: Some(self.host().engine_socket().display().to_string()), target: Some(SYSTEM_SOCKET.to_owned()), ..Mount::default() };
        let host = HostConfig {
            auto_remove: Some(true),
            network_mode: Some("none".to_owned()),
            mounts: Some(vec![socket]),
            log_config: Some(HostConfigLogConfig { typ: Some("none".to_owned()), config: None }),
            ..HostConfig::default()
        };
        let body = ContainerCreateBody {
            image: Some(self.acquire(&probe_image()?, None).await?.id.to_string()),
            user: Some("0".to_owned()),
            entrypoint: Some(["sh", "-c", include_str!("reaper.sh")].map(str::to_owned).into()),
            env: Some(vec![format!("SILENCE={}", silence.as_secs())]),
            labels: Some(labels.collect()),
            attach_stdin: Some(true),
            open_stdin: Some(true),
            stdin_once: Some(true),
            stop_timeout: Some(0),
            host_config: Some(host),
            ..ContainerCreateBody::default()
        };
        let named = CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() };
        let ContainerCreateResponse { id, warnings } = self.api().create_container(Some(named), body).await?;
        warn(&id, warnings);
        let started = async {
            let options = AttachContainerOptions { stream: true, stdin: true, stdout: true, ..AttachContainerOptions::default() };
            let AttachContainerResults { output, mut input } = self.api().attach_container(&id, Some(options)).await?;
            self.launch(&id).await?;
            let frames = output.map(|frame| frame.map(LogOutput::into_bytes).map_err(io::Error::other));
            let mut answers = (Box::pin(StreamReader::new(frames)) as Pin<Box<dyn AsyncBufRead + Send>>).lines();
            input.write_all(format!("{}\n", serde_json::to_string(&scope.filter())?).as_bytes()).await?;
            Reaper::answered(name, &mut answers).await?.ok_or_else(|| DockerError::NotReady { name: name.to_owned(), reason: NotReady::Exited })?;
            Ok(Reaper { name: name.to_owned(), input, answers, silence })
        };
        match started.await {
            Ok(reaper) => Ok(reaper),
            Err(failure) => DockerError::cleaned(Err(failure), self.remove(&id).await),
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
