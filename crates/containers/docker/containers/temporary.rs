use core::{pin::Pin, sync::SyncView};
use std::sync::LazyLock;

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig};
use bollard::query_parameters::CreateContainerOptions;
use oci_spec::image::Platform;
use serde::Deserialize;
use serde_with::{As, DisplayFromStr};
use tokio::io::AsyncWrite;
use zirbana_registry::{PinnedImage, platforms};
use zirbana_terminal::process::CommandOutput;

use crate::client::Docker;
use crate::containers::exec::{Attached, Limits};
use crate::errors::DockerError;
use crate::projects::{Namespace, Project};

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
