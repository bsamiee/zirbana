use core::pin::Pin;
use core::sync::SyncView;

use bollard::container::AttachContainerResults;
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, ExecConfig, HostConfig};
use bollard::query_parameters::{AttachContainerOptions, CreateContainerOptions};
use oci_spec::image::Platform;
use tokio::io::AsyncWrite;
use zirbana_registry::platforms;

use crate::client::{Docker, joined};
use crate::containers::exec::{Attached, Limits, Output};
use crate::containers::health::unchecked;
use crate::errors::DockerError;
use crate::projects::{Namespace, Project, warn};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
#[must_use]
pub struct Temporary {
    docker: Docker,
    id: String,
    _input: SyncView<Pin<Box<dyn AsyncWrite + Send>>>,
}

impl Temporary {
    pub async fn start(docker: &Docker, namespace: &Namespace, body: ContainerCreateBody, platform: Option<&Platform>) -> Result<Self, DockerError> {
        let body = ContainerCreateBody { entrypoint: Some(vec!["cat".to_owned()]), labels: Some(Project::helper(namespace.clone()).labels()), ..body };
        let options = CreateContainerOptions { platform: platform.map_or_default(|platform| platforms::display(platform).to_string()), ..CreateContainerOptions::default() };
        let Attached { id, input, output: _ } = docker.start_held(options, body).await?;
        Ok(Self { docker: docker.clone(), id, _input: SyncView::new(input) })
    }

    #[must_use]
    pub fn id(&self) -> &str { &self.id }

    pub async fn run(&self, command: Vec<String>, limits: Limits) -> Result<Output, DockerError> {
        self.docker.capture(self.id(), ExecConfig { cmd: Some(command), ..ExecConfig::default() }, None, limits).await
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
        let starting = tokio::spawn(async move {
            let ContainerCreateResponse { id, warnings } = docker.api().create_container(Some(options), body).await?;
            warn(&id, warnings);
            let started = async {
                let options = AttachContainerOptions { stream: true, stdin: true, stdout: true, ..AttachContainerOptions::default() };
                let attached = docker.api().attach_container(&id, Some(options)).await?;
                docker.launch(&id).await.map(|_| attached)
            };
            match started.await {
                Ok(AttachContainerResults { input, output }) => Ok(Attached { id, input, output }),
                Err(failure) => DockerError::cleaned(Err(failure), docker.remove(&id).await),
            }
        });
        joined(starting.await)?
    }
}
