use core::{mem::DropGuard, pin::Pin, sync::SyncView};
use std::error::Report;
use std::{path::Path, sync::LazyLock};

use bollard::container::AttachContainerResults;
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, HostConfig, HostConfigLogConfig, Mount, MountType};
use bollard::query_parameters::{AttachContainerOptions, CreateContainerOptions};
use futures::FutureExt;
use oci_spec::image::Platform;
use serde::Deserialize;
use serde_with::{As, DisplayFromStr};
use tokio::io::AsyncWrite;
use zirbana_registry::{PinnedImage, platforms};
use zirbana_terminal::process::{CommandError, ExitStatus};

use super::commands::{Attached, Commands};
use super::files::Upload;
use super::health::unchecked;
use super::specification::ContainerSpec;
use crate::client::{Docker, ProjectClient, hosts::SYSTEM_SOCKET, warn};
use crate::errors::{DockerError, NotReady};
use crate::ownership::Project;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_with::apply(PinnedImage => #[serde(with = "As::<DisplayFromStr>")])]
#[derive(Debug, Deserialize)]
pub struct Images {
    pub curl: PinnedImage,
    pub kube_proxy: PinnedImage,
    pub sshd: PinnedImage,
}

#[derive(Debug)]
#[must_use]
pub struct Container {
    client: ProjectClient,
    id: String,
    _input: SyncView<Pin<Box<dyn AsyncWrite + Send>>>,
}

impl Container {
    pub async fn start(client: &ProjectClient, body: ContainerCreateBody, platform: Option<&Platform>) -> Result<Self, DockerError> {
        let body = ContainerCreateBody { entrypoint: Some(vec!["cat".to_owned()]), cmd: None, tty: Some(false), labels: Some(Project::helper(client.project.namespace.clone()).labels()), ..body };
        let options = CreateContainerOptions { platform: platform.map_or_default(|platform| platforms::display(platform).to_string()), ..CreateContainerOptions::default() };
        let Attached { id, input, .. } = client.start_attached(options, body, Vec::new()).boxed().await?;
        Ok(Self { client: client.clone(), id, _input: SyncView::new(input) })
    }

    pub async fn with_curl(client: &ProjectClient, host: HostConfig) -> Result<Self, DockerError> {
        let image = client.acquire(&IMAGES.curl, None).boxed().await?.id.to_string();
        let body = ContainerCreateBody { image: Some(image), user: Some("0".to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
        Self::start(client, body, None).await
    }

    pub async fn in_network(client: &ProjectClient, network: String) -> Result<Self, DockerError> { Self::with_curl(client, HostConfig { network_mode: Some(network), ..HostConfig::default() }).await }
    pub async fn beside(client: &ProjectClient, container: &str) -> Result<Self, DockerError> { Self::in_network(client, format!("container:{container}")).await }

    pub fn id(&self) -> &str { &self.id }
    pub fn commands(&self) -> Commands<'_> { self.client.commands(&self.id) }

    pub async fn scoped<T, E: From<DockerError>>(self, work: impl AsyncFnOnce(&Self) -> Result<T, E>) -> Result<T, E> {
        let done = work(&self).await;
        released(done, self.close().await)
    }

    pub async fn close(self) -> Result<(), DockerError> { self.client.unfenced().remove(self.id()).await }
}

// --- [VALUES] --------------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "The bundled TOML names each image by digest")]
pub static IMAGES: LazyLock<Images> = LazyLock::new(|| toml::from_str(include_str!("images.toml")).expect("pinned helper images"));

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ProjectClient {
    pub async fn isolated<T, E: From<DockerError>>(&self, spec: &ContainerSpec, work: impl AsyncFnOnce(&super::Container) -> Result<T, E>) -> Result<T, E> {
        let (docker, stated) = (self.clone(), spec.clone());
        let creating = async move {
            docker.acquire(&stated.image, None).await?;
            docker.require_idle_volumes(&stated).await?;
            let id = docker.create(&stated).await?;
            let remove = async move |docker: Docker, id: String| docker.stop_and_remove(&id).await;
            Ok::<_, DockerError>(docker.guard(id, "an isolated container stays until somebody removes it", remove))
        };
        let id = self.finishing(Box::pin(creating)).await?;
        let running = async {
            self.start(spec, &id).await?;
            let started = self.container(&id).await?.ok_or_else(|| DockerError::missing(&spec.name))?;
            work(&started).await
        };
        let worked = running.await;
        let removed = self.unfenced().stop_and_remove(&id).await;
        drop(DropGuard::dismiss(id));
        released(worked, removed)
    }
}

impl Docker {
    pub(crate) async fn start_with_engine<T, Answer: Future<Output = Result<T, DockerError>>>(
        &self,
        options: CreateContainerOptions,
        program: ContainerCreateBody,
        answered: impl Fn(Attached) -> Answer,
    ) -> Result<(String, T), DockerError> {
        let (host, standard) = (self.host().engine_socket(), Path::new(SYSTEM_SOCKET));
        let image = self.acquire(&IMAGES.curl, None).await?.id.to_string();
        let start_at = async |socket: &Path| {
            let mount = Mount { typ: Some(MountType::BIND), source: Some(socket.display().to_string()), target: Some(SYSTEM_SOCKET.to_owned()), ..Mount::default() };
            let unconfined = vec!["label=disable".to_owned()];
            let host = HostConfig { network_mode: Some("none".to_owned()), mounts: Some(vec![mount]), security_opt: Some(unconfined), ..HostConfig::default() };
            let program = ContainerCreateBody { image: Some(image.clone()), user: Some("0".to_owned()), stdin_once: Some(false), host_config: Some(host), ..program.clone() };
            let attached = self.start_attached(options.clone(), program, Vec::new()).await?;
            let id = attached.id.clone();
            DockerError::undone(answered(attached).await, self.unfenced().remove(&id)).await.map(|answer| (id, answer))
        };
        match start_at(host).await {
            Err(refused) if host != standard => {
                tracing::info!(socket = %host.display(), error = %Report::new(refused), "no container reaches the engine through this socket, so its standard one is tried");
                start_at(standard).await
            }
            started => started,
        }
    }

    pub(crate) async fn attach(&self, id: &str, streams: AttachContainerOptions) -> Result<AttachContainerResults, DockerError> {
        let options = AttachContainerOptions { stream: true, stdout: true, ..streams };
        self.api().attach_container(id, Some(options)).await.map_err(DockerError::operation("attach to container", id))
    }

    pub(crate) async fn start_attached(&self, options: CreateContainerOptions, body: ContainerCreateBody, uploads: Vec<Upload>) -> Result<Attached, DockerError> {
        let unlogged = HostConfigLogConfig { typ: Some("none".to_owned()), config: None };
        let host = HostConfig { auto_remove: Some(true), log_config: Some(unlogged), ..body.host_config.unwrap_or_default() };
        let body = ContainerCreateBody {
            attach_stdin: Some(true),
            open_stdin: Some(true),
            stdin_once: body.stdin_once.or(Some(true)),
            stop_timeout: Some(0),
            healthcheck: Some(unchecked()),
            host_config: Some(host),
            ..body
        };
        let (docker, cleanup) = (self.clone(), self.unfenced());
        let starting = async move {
            let created = DockerError::operation("create a container from", body.image.clone().unwrap_or_default());
            let ContainerCreateResponse { id, warnings } = docker.api().create_container(Some(options), body).await.map_err(created)?;
            warn(&id, warnings);
            let started = async {
                docker.upload(&id, &uploads).await?;
                let attached = docker.attach(&id, AttachContainerOptions { stdin: true, ..AttachContainerOptions::default() }).await?;
                docker.launch(&id).await.map(|_| attached)
            };
            let AttachContainerResults { input, output } = DockerError::undone(started.await, cleanup.remove(&id)).await?;
            Ok(Attached { id, input, output })
        };
        self.finishing(Box::pin(starting)).await
    }
}

fn released<T, E: From<DockerError>>(done: Result<T, E>, removed: Result<(), DockerError>) -> Result<T, E> {
    match (done, removed) {
        (Err(failure), Err(left)) => {
            tracing::warn!(error = %Report::new(left), "could not remove a temporary container");
            Err(failure)
        }
        (done, removed) => done.and_then(|value| Ok(removed.map(|()| value)?)),
    }
}

pub(crate) fn reached(container: &str, printed: Option<&str>) -> Result<(), DockerError> {
    let reason = match printed.map(str::parse::<u32>) {
        Some(Ok(0)) => return Ok(()),
        Some(Ok(status)) => NotReady::Failed(CommandError { command: "curl".to_owned(), status: ExitStatus::Exited(status), diagnostic: String::new() }),
        Some(Err(_)) | None => NotReady::Exited { exit: None, output: printed.map(str::to_owned) },
    };
    Err(DockerError::NotReady { name: container.to_owned(), reason })
}
