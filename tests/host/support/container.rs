use core::pin::pin;
use core::time::Duration;
use std::io::{self, ErrorKind};

use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerWaitResponse, HostConfig, HostConfigLogConfig};
use bollard::query_parameters::{CreateContainerOptions, LogsOptions, WaitContainerOptions};
use futures::TryStreamExt;
use tokio::time::timeout;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::project::{Project, labels};

use super::cleanup::Cleanup;
use super::{Failure, Failures, unique};

// --- [EXECUTION] -----------------------------------------------------------------------

pub(crate) async fn run_image(docker: &Docker, image: &str, command: &[&str]) -> Result<(String, i64, Vec<u8>, Vec<u8>), Box<dyn core::error::Error>> {
    let name = unique("host-image-run");
    let project = Project::Fixture { label: name.parse().map_err(io::Error::other)?, home: None, scope: None };
    let host = HostConfig { log_config: Some(HostConfigLogConfig { typ: Some("local".to_owned()), config: None }), ..HostConfig::default() };
    let body = ContainerCreateBody {
        image: Some(image.to_owned()),
        cmd: Some(command.iter().map(|&argument| argument.to_owned()).collect()),
        labels: Some(labels(&project)),
        host_config: Some(host),
        ..ContainerCreateBody::default()
    };
    let options = CreateContainerOptions { name: Some(name.clone()), ..CreateContainerOptions::default() };
    let cleanup = Cleanup::containers(docker, vec![name]);
    let running = async {
        let id = docker.create_container(Some(options), body).await.map_err(io::Error::other)?.id;
        docker.start_container(&id, None).await.map_err(io::Error::other)?;
        let exit = waited(docker, &id, None).await?;
        let (inspected, logs) = tokio::join!(docker.inspect_container(&id, None), output(docker, &id));
        let image = inspected.map_err(io::Error::other)?.image.ok_or_else(|| io::Error::other(format!("Docker omitted the image ID of container `{id}`")))?;
        let (stdout, stderr) = logs?;
        Ok((image, exit, stdout, stderr))
    };
    let ran = timeout(Duration::from_secs(30), running).await.map_err(io::Error::from).flatten();
    match (ran, cleanup.closed().await) {
        (Ok(output), Ok(())) => Ok(output),
        (Err(source), Ok(())) | (Ok(_), Err(source)) => Err(source.into()),
        (Err(run), Err(release)) =>
            Err(Failures(vec![Failure { subject: format!("run image `{image}`"), source: run }, Failure { subject: format!("clean up after image `{image}`"), source: release }]).into()),
    }
}

async fn output(docker: &Docker, id: &str) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let options = LogsOptions { stdout: true, stderr: true, ..LogsOptions::default() };
    docker
        .logs(id, Some(options))
        .map_err(io::Error::other)
        .try_fold((Vec::new(), Vec::new()), async |(mut stdout, mut stderr), frame| {
            match frame {
                LogOutput::StdOut { message } => stdout.extend_from_slice(&message),
                LogOutput::StdErr { message } => stderr.extend_from_slice(&message),
                other => Err(io::Error::new(ErrorKind::InvalidData, format!("unexpected Docker log frame for container `{id}`: {other:?}")))?,
            }
            Ok((stdout, stderr))
        })
        .await
}

// --- [WAIT] ----------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub(super) enum WaitError {
    #[error("Docker ended the wait for container `{0}` without a result")]
    Closed(String),
    #[error(transparent)]
    Daemon(#[from] Error),
}

impl From<WaitError> for io::Error {
    fn from(source: WaitError) -> Self {
        let kind = match source {
            WaitError::Closed(_) => ErrorKind::UnexpectedEof,
            WaitError::Daemon(_) => ErrorKind::Other,
        };
        Self::new(kind, source)
    }
}

pub(super) async fn waited(docker: &bollard::Docker, id: &str, options: Option<WaitContainerOptions>) -> Result<i64, WaitError> {
    match pin!(docker.wait_container(id, options)).try_next().await {
        Ok(Some(ContainerWaitResponse { status_code, error })) => match error.and_then(|error| error.message).filter(|message| !message.is_empty()) {
            Some(error) => Err(Error::DockerContainerWaitError { error, code: status_code }.into()),
            None => Ok(status_code),
        },
        Err(Error::DockerContainerWaitError { code, error }) if error.is_empty() => Ok(code),
        Ok(None) => Err(WaitError::Closed(id.to_owned())),
        Err(source) => Err(source.into()),
    }
}
