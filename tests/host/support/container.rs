use core::time::Duration;
use std::io::{self, ErrorKind};

use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, HostConfig, HostConfigLogConfig};
use bollard::query_parameters::{CreateContainerOptions, LogsOptions};
use futures::TryStreamExt;
use tokio::time::timeout;
use zirbana_docker::command::Exit;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::DockerError;
use zirbana_docker::project::{Label, Project, labels};
use zirbana_docker::rollout::warned;

use super::cleanup::Cleanup;
use super::{paired, unique};

// --- [EXECUTION] -----------------------------------------------------------------------

pub(crate) async fn run_image(docker: &Docker, image: &str, command: &[&str]) -> Result<(String, i64, Vec<u8>, Vec<u8>), Box<dyn core::error::Error>> {
    let name = unique("host-image-run");
    let project = Project::Fixture { label: name.parse().map_err(io::Error::other)?, home: None, scope: None };
    let host = HostConfig { log_config: Some(HostConfigLogConfig { typ: Some("local".to_owned()), config: None }), ..HostConfig::default() };
    let body = ContainerCreateBody {
        image: Some(image.to_owned()),
        cmd: Some(command.iter().map(|&argument| argument.to_owned()).collect()),
        labels: Some(labels(&project)),
        tty: Some(false),
        host_config: Some(host),
        ..ContainerCreateBody::default()
    };
    let options = CreateContainerOptions { name: Some(name), ..CreateContainerOptions::default() };
    let mut cleanup = Cleanup::labelled(docker, Label::Project, project.to_string(), None);
    let running = async {
        let ContainerCreateResponse { id, warnings } = docker.create_container(Some(options), body).await.map_err(io::Error::other)?;
        cleanup.acquired_container(id.clone());
        warned(&id, warnings);
        docker.start_container(&id, None).await.map_err(io::Error::other)?;
        let exit = exit_code(docker.wait_exit(&id, None).await)?;
        let inspect = async { docker.inspect_container(&id, None).await.map_err(io::Error::other)?.image.ok_or_else(|| io::Error::other(format!("Docker omitted the image ID of container `{id}`"))) };
        let (inspected, logs) = tokio::join!(inspect, output(docker, &id));
        let (image_id, (stdout, stderr)) = paired(inspected, logs, || [format!("inspect container `{id}`"), format!("read logs for container `{id}`")])?;
        Ok((image_id, exit, stdout, stderr))
    };
    let ran = timeout(Duration::from_secs(30), running).await.map_err(io::Error::from).flatten();
    let (output, ()) = paired(ran, cleanup.closed().await, || [format!("run image `{image}`"), format!("clean up after image `{image}`")])?;
    Ok(output)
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

pub(super) fn exit_code(outcome: Result<Exit, DockerError>) -> io::Result<i64> {
    match outcome {
        Ok(Exit { status, message: Some(error) }) if !error.is_empty() => Err(io::Error::other(Error::DockerContainerWaitError { error, code: status })),
        Ok(Exit { status, .. }) => Ok(status),
        Err(source @ DockerError::Unanswered { .. }) => Err(io::Error::new(ErrorKind::UnexpectedEof, source)),
        Err(DockerError::Io(source)) => Err(source),
        Err(source) => Err(io::Error::other(source)),
    }
}
