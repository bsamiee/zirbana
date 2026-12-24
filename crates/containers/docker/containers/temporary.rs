use core::pin::pin;

use bollard::container::AttachContainerResults;
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, HostConfigLogConfig};
use bollard::query_parameters::{AttachContainerOptions, CreateContainerOptions, WaitContainerOptions};

use crate::client::{Docker, joined, within};
use crate::containers::exec::{Exit, ExitCause, Limits, Output, collect};
use crate::containers::health::unchecked;
use crate::errors::DockerError;
use crate::projects::warn;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
#[must_use]
pub struct Temporary {
    docker: Docker,
    id: Option<String>,
}

impl Temporary {
    pub async fn create(docker: &Docker, body: ContainerCreateBody, platform: Option<String>) -> Result<Self, DockerError> {
        let mut body = ContainerCreateBody { healthcheck: body.healthcheck.or_else(|| Some(unchecked())), ..body };
        let host = body.host_config.get_or_insert_default();
        host.auto_remove = Some(true);
        host.log_config.get_or_insert_with(|| HostConfigLogConfig { typ: Some("none".to_owned()), config: None });
        let docker = docker.clone();
        let creating = tokio::spawn(async move {
            let options = CreateContainerOptions { platform: platform.unwrap_or_default(), ..CreateContainerOptions::default() };
            let ContainerCreateResponse { id, warnings } = docker.api().create_container(Some(options), body).await?;
            warn(&id, warnings);
            Ok(Self { docker, id: Some(id) })
        });
        joined(creating.await)?
    }

    #[must_use]
    pub fn id(&self) -> &str { self.id.as_deref().unwrap_or_default() }

    pub async fn run(&self, limits: Limits) -> Result<Output, DockerError> {
        let id = self.id();
        within(limits.within, id, async {
            let options = AttachContainerOptions { stream: true, stdout: true, stderr: true, ..AttachContainerOptions::default() };
            let AttachContainerResults { output, input: _ } = self.docker.api().attach_container(id, Some(options)).await?;
            let mut exit = pin!(self.docker.wait_exit(id, Some(WaitContainerOptions { condition: "removed".to_owned() })));
            let mut run = pin!(async {
                let mut start = pin!(self.docker.launch(id));
                let mut reading = pin!(collect(output, id, limits.bytes));
                tokio::select! {
                    settled = &mut start => { settled?; reading.await }
                    captured = &mut reading => { let captured = captured?; start.await?; Ok::<_, DockerError>(captured) }
                }
            });
            let (exit, captured) = tokio::select! {
                biased;
                ended = &mut exit => (ended?, run.await?),
                captured = &mut run => { let captured = captured?; (exit.await?, captured) }
            };
            match exit {
                Exit { status, cause: Some(ExitCause::Engine(error)) } => Err(DockerError::operation("wait for container", id)(Error::DockerContainerWaitError { error, code: status })),
                Exit { status, .. } => Ok(Output { status, ..captured }),
            }
        })
        .await
    }

    pub async fn close(mut self) -> Result<(), DockerError> {
        let Some(id) = self.id.take() else { return Ok(()) };
        let docker = self.docker.clone();
        joined(tokio::spawn(async move { docker.remove(&id).await }).await)?
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if let (Some(id), Ok(runtime)) = (self.id.take(), tokio::runtime::Handle::try_current()) {
            let docker = self.docker.clone();
            drop(runtime.spawn(async move {
                drop(docker.remove(&id).await.inspect_err(|error| tracing::warn!(container = id, %error, "could not remove a temporary container")));
            }));
        }
    }
}
