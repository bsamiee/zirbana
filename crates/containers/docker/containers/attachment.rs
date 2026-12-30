use core::future::ready;
use core::pin::Pin;
use std::io;

use bollard::container::{AttachContainerResults, LogOutput};
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, HostConfig, HostConfigLogConfig};
use bollard::query_parameters::{AttachContainerOptions, CreateContainerOptions};
use futures::{Stream, TryStreamExt};
use tokio::io::{AsyncRead, AsyncWrite, Join, join};
use tokio_util::io::StreamReader;

use super::{files::Upload, health::unchecked};
use crate::client::{Docker, warn};
use crate::errors::DockerError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug)]
pub struct Attached {
    pub id: String,
    #[debug(skip)]
    pub input: Pin<Box<dyn AsyncWrite + Send>>,
    #[debug(skip)]
    pub output: Pin<Box<dyn Stream<Item = Result<LogOutput, Error>> + Send>>,
}

impl Attached {
    #[must_use]
    pub fn into_stream(self) -> Join<Pin<Box<dyn AsyncRead + Send>>, Pin<Box<dyn AsyncWrite + Send>>> {
        let Self { id, input, output } = self;
        let received = output.map_err(io::Error::other).try_filter_map(move |frame| {
            ready(Ok(match frame {
                LogOutput::StdErr { message } => {
                    tracing::debug!(id, message = %String::from_utf8_lossy(&message), "a program in a container reports");
                    None
                }
                frame => Some(frame.into_bytes()),
            }))
        });
        let output: Pin<Box<dyn AsyncRead + Send>> = Box::pin(StreamReader::new(received));
        join(output, input)
    }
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
            let image = body.image.as_deref().unwrap_or_default();
            loop {
                let creating = docker.api().create_container(Some(options.clone()), body.clone());
                let ContainerCreateResponse { id, warnings } = creating.await.map_err(DockerError::operation("create a container from", image))?;
                warn(&id, warnings);
                let started = async {
                    docker.upload(&id, &uploads).await?;
                    let attached = docker.attach(&id, AttachContainerOptions { stdin: true, ..AttachContainerOptions::default() }).await?;
                    docker.launch(&id).await.map(|_| attached)
                };
                match started.await {
                    Ok(AttachContainerResults { input, output }) => break Ok(Attached { id, input, output }),
                    Err(failure) if was_removed(&id, &failure) => cleanup.remove_by_force(&id).await?,
                    Err(failure) => break DockerError::cleaned(Err(failure), cleanup.remove_by_force(&id).await),
                }
            }
        };
        self.finishing(Box::pin(starting)).await
    }
}

fn was_removed(id: &str, failure: &DockerError) -> bool {
    matches!(failure, DockerError::Operation { source: Error::DockerResponseServerError { status_code: 404 | 409, message }, .. } if message.ends_with(id) || message.contains("is marked for removal"))
}
