use core::{pin::Pin, sync::SyncView};
use std::sync::LazyLock;

use bollard::models::{ContainerCreateBody, ContainerCreateResponse, ExecConfig, HostConfig};
use bollard::query_parameters::{AttachContainerOptions, CreateContainerOptions};
use bollard::{container::AttachContainerResults, errors::Error};
use oci_spec::image::Platform;
use serde::Deserialize;
use tokio::io::AsyncWrite;
use zirbana_registry::{PinnedImage, platforms};
use zirbana_terminal::process::CommandOutput;

use crate::client::Docker;
use crate::containers::exec::{Attached, Limits};
use crate::projects::{Namespace, Project, warn};
use crate::{containers::health::unchecked, errors::DockerError};

// --- [VALUES] --------------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "The bundled TOML names each image by digest")]
pub static IMAGES: LazyLock<Images> = LazyLock::new(|| toml::from_str(include_str!("images.toml")).expect("pinned helper images"));

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct Images {
    pub curl: PinnedImage,
    pub kube_proxy: PinnedImage,
}

#[derive(Debug)]
#[must_use]
pub struct HelperContainer {
    docker: Docker,
    id: String,
    _input: SyncView<Pin<Box<dyn AsyncWrite + Send>>>,
}

impl HelperContainer {
    pub async fn start(docker: &Docker, namespace: &Namespace, body: ContainerCreateBody, platform: Option<&Platform>) -> Result<Self, DockerError> {
        let body = ContainerCreateBody { entrypoint: Some(vec!["cat".to_owned()]), labels: Some(Project::helper(namespace.clone()).labels()), ..body };
        let options = CreateContainerOptions { platform: platform.map_or_default(|platform| platforms::display(platform).to_string()), ..CreateContainerOptions::default() };
        let Attached { id, input, .. } = docker.start_attached(options, body).await?;
        Ok(Self { docker: docker.clone(), id, _input: SyncView::new(input) })
    }

    pub(crate) async fn with_curl(docker: &Docker, namespace: &Namespace, host: HostConfig) -> Result<Self, DockerError> {
        let image = docker.acquire(&IMAGES.curl, None).await?.id.to_string();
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

    pub async fn close(self) -> Result<(), DockerError> { self.docker.unfenced().remove_with(self.id(), true).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub(crate) async fn start_attached(&self, options: CreateContainerOptions, body: ContainerCreateBody) -> Result<Attached, DockerError> {
        let host = HostConfig { auto_remove: Some(true), ..body.host_config.unwrap_or_default() };
        let body =
            ContainerCreateBody { attach_stdin: Some(true), open_stdin: Some(true), stdin_once: Some(true), stop_timeout: Some(0), healthcheck: Some(unchecked()), host_config: Some(host), ..body };
        let (docker, cleanup) = (self.clone(), self.unfenced());
        let starting = async move {
            let image = body.image.clone().unwrap_or_default();
            loop {
                let creating = docker.api().create_container(Some(options.clone()), body.clone());
                let ContainerCreateResponse { id, warnings } = creating.await.map_err(DockerError::operation("create a helper container from", &image))?;
                warn(&id, warnings);
                let started = async {
                    let streams = AttachContainerOptions { stream: true, stdin: true, stdout: true, ..AttachContainerOptions::default() };
                    let attached = docker.api().attach_container(&id, Some(streams)).await.map_err(DockerError::operation("attach to container", &id))?;
                    docker.launch(&id).await.map(|_| attached)
                };
                match started.await {
                    Ok(AttachContainerResults { input, output }) => break Ok(Attached { id, input, output }),
                    Err(failure) if was_removed(&id, &failure) => cleanup.remove_with(&id, true).await?,
                    Err(failure) => break DockerError::cleaned(Err(failure), cleanup.remove_with(&id, true).await),
                }
            }
        };
        self.finishing(Box::pin(starting)).await
    }
}

fn was_removed(id: &str, failure: &DockerError) -> bool {
    matches!(failure, DockerError::Operation { source: Error::DockerResponseServerError { status_code: 404 | 409, message }, .. } if message.ends_with(id) || message.contains("is marked for removal"))
}
