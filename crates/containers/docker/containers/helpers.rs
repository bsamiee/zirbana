use core::pin::Pin;
use core::sync::SyncView;
use std::sync::LazyLock;

use bollard::container::AttachContainerResults;
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, ExecConfig, HostConfig};
use bollard::query_parameters::{AttachContainerOptions, CreateContainerOptions};
use oci_spec::image::Platform;
use serde::Deserialize;
use tokio::io::AsyncWrite;
use zirbana_registry::{PinnedImage, platforms};

use crate::client::Docker;
use crate::containers::exec::{Attached, Limits, Output};
use crate::containers::health::unchecked;
use crate::errors::DockerError;
use crate::projects::{Namespace, Project, warn};

// --- [VALUES] --------------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "The bundled TOML names each image by digest")]
pub static IMAGES: LazyLock<Images> = LazyLock::new(|| toml::from_str(include_str!("../images.toml")).expect("pinned helper images"));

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
        let Attached { id, input, output: _ } = docker.start_held(options, body).await?;
        Ok(Self { docker: docker.clone(), id, _input: SyncView::new(input) })
    }

    pub(crate) async fn with_curl(docker: &Docker, namespace: &Namespace, host: HostConfig) -> Result<Self, DockerError> {
        let image = docker.acquire(&IMAGES.curl, None).await?.id.to_string();
        let body = ContainerCreateBody { image: Some(image), user: Some("0".to_owned()), host_config: Some(host), ..ContainerCreateBody::default() };
        Self::start(docker, namespace, body, None).await
    }

    pub(crate) async fn in_network(docker: &Docker, namespace: &Namespace, network: String) -> Result<Self, DockerError> {
        Self::with_curl(docker, namespace, HostConfig { network_mode: Some(network), ..HostConfig::default() }).await
    }

    #[must_use]
    pub fn id(&self) -> &str { &self.id }

    pub async fn run(&self, command: Vec<String>, limits: Limits) -> Result<Output, DockerError> {
        self.docker.capture(self.id(), ExecConfig { cmd: Some(command), ..ExecConfig::default() }, None, limits).await
    }

    pub async fn scoped<T>(self, work: impl AsyncFnOnce(&Self) -> Result<T, DockerError>) -> Result<T, DockerError> {
        let done = work(&self).await;
        DockerError::cleaned(done, self.close().await)
    }

    pub async fn close(self) -> Result<(), DockerError> { self.docker.remove(self.id()).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub(crate) async fn start_held(&self, options: CreateContainerOptions, body: ContainerCreateBody) -> Result<Attached, DockerError> {
        let host = HostConfig { auto_remove: Some(true), ..body.host_config.unwrap_or_default() };
        let body =
            ContainerCreateBody { attach_stdin: Some(true), open_stdin: Some(true), stdin_once: Some(true), stop_timeout: Some(0), healthcheck: Some(unchecked()), host_config: Some(host), ..body };
        let docker = self.clone();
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
                    Err(failure) if was_removed(&id, &failure) => docker.remove(&id).await?,
                    Err(failure) => break DockerError::cleaned(Err(failure), docker.remove(&id).await),
                }
            }
        };
        self.finishing(Box::pin(starting)).await
    }
}

fn was_removed(id: &str, failure: &DockerError) -> bool {
    match failure {
        DockerError::Operation { source: Error::DockerResponseServerError { status_code: 404, message }, .. } => message.ends_with(id),
        DockerError::Operation { source: Error::DockerResponseServerError { status_code: 409, message }, .. } => message.contains("is marked for removal"),
        _ => false,
    }
}
