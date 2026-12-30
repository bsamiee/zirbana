use core::{mem::DropGuard, pin::Pin, sync::SyncView};
use std::error::Report;
use std::{path::Path, sync::LazyLock};

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount, MountType};
use bollard::query_parameters::CreateContainerOptions;
use futures::FutureExt;
use oci_spec::image::Platform;
use serde::Deserialize;
use serde_with::{As, DisplayFromStr};
use tokio::{io::AsyncWrite, runtime::Handle};
use zirbana_registry::{PinnedImage, platforms};
use zirbana_terminal::process::CommandOutput;

use super::{attachment::Attached, exec::Limits, specification::ContainerSpec};
use crate::client::{Docker, hosts::SYSTEM_SOCKET};
use crate::errors::DockerError;
use crate::ownership::{Namespace, Project};

// --- [VALUES] --------------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "The bundled TOML names each image by digest")]
pub static IMAGES: LazyLock<Images> = LazyLock::new(|| toml::from_str(include_str!("images.toml")).expect("pinned helper images"));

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
    docker: Docker,
    id: String,
    _input: SyncView<Pin<Box<dyn AsyncWrite + Send>>>,
}

impl Container {
    pub async fn start(docker: &Docker, namespace: &Namespace, body: ContainerCreateBody, platform: Option<&Platform>) -> Result<Self, DockerError> {
        let body = ContainerCreateBody { entrypoint: Some(vec!["cat".to_owned()]), cmd: None, tty: Some(false), labels: Some(Project::helper(namespace.clone()).labels()), ..body };
        let options = CreateContainerOptions { platform: platform.map_or_default(|platform| platforms::display(platform).to_string()), ..CreateContainerOptions::default() };
        let Attached { id, input, .. } = docker.start_attached(options, body, Vec::new()).boxed().await?;
        Ok(Self { docker: docker.clone(), id, _input: SyncView::new(input) })
    }

    pub(crate) async fn with_curl(docker: &Docker, namespace: &Namespace, host: HostConfig) -> Result<Self, DockerError> {
        let image = docker.acquire(&IMAGES.curl, None).boxed().await?.id.to_string();
        let body = ContainerCreateBody { image: Some(image), user: Some("0".to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
        Self::start(docker, namespace, body, None).await
    }

    pub async fn in_network(docker: &Docker, namespace: &Namespace, network: String) -> Result<Self, DockerError> {
        Self::with_curl(docker, namespace, HostConfig { network_mode: Some(network), ..HostConfig::default() }).await
    }

    #[must_use]
    pub fn id(&self) -> &str { &self.id }

    pub async fn run(&self, command: Vec<String>, limits: Limits) -> Result<CommandOutput, DockerError> {
        self.docker.capture(self.id(), ExecConfig { cmd: Some(command), ..ExecConfig::default() }, None, limits).await
    }

    pub async fn scoped<T>(self, work: impl AsyncFnOnce(&Self) -> Result<T, DockerError>) -> Result<T, DockerError> {
        let done = work(&self).await;
        DockerError::cleaned(done, self.close().await)
    }

    pub async fn close(self) -> Result<(), DockerError> { self.docker.unfenced().remove_by_force(self.id()).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ISOLATION]

impl Docker {
    pub async fn isolated<T, E: From<DockerError>>(&self, spec: &ContainerSpec, work: impl AsyncFnOnce(&super::Container) -> Result<T, E>) -> Result<T, E> {
        let (docker, stated, runtime) = (self.clone(), spec.clone(), Handle::current());
        let creating = async move {
            docker.acquire(&stated.image, None).await?;
            docker.require_idle_volumes(&stated).await?;
            let id = docker.create(&stated).await?;
            let release = move |id: String| {
                docker.release_later(&runtime, async move |docker: Self| {
                    let removed = docker.stop_and_remove(&id).await;
                    removed.unwrap_or_else(|error| tracing::warn!(id, error = %Report::new(error), "an isolated container stays until somebody removes it"));
                });
            };
            Ok::<_, DockerError>(DropGuard::new(id, release))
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
        match (worked, removed) {
            (Err(failure), removed) => {
                removed.unwrap_or_else(|error| tracing::warn!(name = spec.name, error = %Report::new(error), "could not remove an isolated container"));
                Err(failure)
            }
            (Ok(value), removed) => Ok(removed.map(|()| value)?),
        }
    }
}

// --- [ENGINE_ACCESS]

impl Docker {
    pub(crate) async fn start_with_engine<T, Answer: Future<Output = Result<T, DockerError>>>(
        &self,
        options: CreateContainerOptions,
        program: ContainerCreateBody,
        answered: impl Fn(Attached) -> Answer,
    ) -> Result<(String, T), DockerError> {
        let (host, standard) = (self.host().engine_socket(), Path::new(SYSTEM_SOCKET));
        let image = self.acquire(&IMAGES.curl, None).await?.id.to_string();
        let program = ContainerCreateBody { image: Some(image), user: Some("0".to_owned()), stdin_once: Some(false), ..program };
        match self.start_at_socket(host, options.clone(), program.clone(), &answered).await {
            Err(refused) if host != standard => {
                tracing::info!(socket = %host.display(), error = %Report::new(refused), "no container reaches the engine through this socket, so its standard one is tried");
                self.start_at_socket(standard, options, program, &answered).await
            }
            started => started,
        }
    }

    async fn start_at_socket<T, Answer: Future<Output = Result<T, DockerError>>>(
        &self,
        socket: &Path,
        options: CreateContainerOptions,
        program: ContainerCreateBody,
        answered: &impl Fn(Attached) -> Answer,
    ) -> Result<(String, T), DockerError> {
        let mount = Mount { typ: Some(MountType::BIND), source: Some(socket.display().to_string()), target: Some(SYSTEM_SOCKET.to_owned()), ..Mount::default() };
        let unconfined = vec!["label=disable".to_owned()];
        let host = HostConfig { network_mode: Some("none".to_owned()), mounts: Some(vec![mount]), security_opt: Some(unconfined), ..HostConfig::default() };
        let attached = self.start_attached(options, ContainerCreateBody { host_config: Some(host), ..program }, Vec::new()).await?;
        let id = attached.id.clone();
        match answered(attached).await {
            Ok(answer) => Ok((id, answer)),
            Err(failure) => DockerError::cleaned(Err(failure), self.unfenced().remove_by_force(&id).await),
        }
    }
}
