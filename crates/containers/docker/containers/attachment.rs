use core::pin::Pin;

use bollard::container::{AttachContainerResults, LogOutput};
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, HostConfig, HostConfigLogConfig};
use bollard::query_parameters::{AttachContainerOptions, CreateContainerOptions};
use futures::Stream;
use tokio::io::AsyncWrite;

use super::{files::Upload, health::unchecked};
use crate::client::{Docker, warn};
use crate::errors::DockerError;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Attached {
    pub(crate) id: String,
    pub(crate) input: Pin<Box<dyn AsyncWrite + Send>>,
    pub(crate) output: Pin<Box<dyn Stream<Item = Result<LogOutput, Error>> + Send>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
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
