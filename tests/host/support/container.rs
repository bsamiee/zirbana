use core::time::Duration;
use std::io::{self, ErrorKind};

use bollard::container::LogOutput;
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, HostConfig, HostConfigLogConfig};
use bollard::query_parameters::{CreateContainerOptions, LogsOptions};
use futures::TryStreamExt;
use tokio::time::timeout;
use zirbana_docker::Docker;
use zirbana_docker::projects::warn;
use zirbana_docker_tests::Object;

use super::{own, unique};

// --- [EXECUTION] -----------------------------------------------------------------------

pub(crate) async fn run_image(docker: &Docker, image: &str, command: &[&str]) -> Result<(String, i64, Vec<u8>, Vec<u8>), Box<dyn core::error::Error>> {
    let name = unique("host-image-run");
    own(docker, &[Object::Named(&name)])?;
    let host = HostConfig { log_config: Some(HostConfigLogConfig { typ: Some("local".to_owned()), config: None }), ..HostConfig::default() };
    let body = ContainerCreateBody {
        image: Some(image.to_owned()),
        cmd: Some(command.iter().map(|&argument| argument.to_owned()).collect()),
        tty: Some(false),
        host_config: Some(host),
        ..ContainerCreateBody::default()
    };
    let options = CreateContainerOptions { name: Some(name), ..CreateContainerOptions::default() };
    let running = async {
        let ContainerCreateResponse { id, warnings } = docker.api().create_container(Some(options), body).await.map_err(io::Error::other)?;
        warn(&id, warnings);
        docker.api().start_container(&id, None).await.map_err(io::Error::other)?;
        let exit = docker.wait_exit(&id, None).await.map_err(io::Error::other)?.status;
        let used = docker.container(&id).await.map_err(io::Error::other)?.and_then(|held| held.image).ok_or_else(|| io::Error::other(format!("Docker lost container `{id}`")))?;
        let (stdout, stderr) = output(docker, &id).await?;
        Ok((used, exit, stdout, stderr))
    };
    Ok(timeout(Duration::from_secs(30), running).await.map_err(io::Error::from).flatten()?)
}

async fn output(docker: &Docker, id: &str) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let options = LogsOptions { stdout: true, stderr: true, ..LogsOptions::default() };
    docker
        .api()
        .logs(id, Some(options))
        .map_err(io::Error::other)
        .try_fold((Vec::new(), Vec::new()), async |(mut stdout, mut stderr), frame| {
            match frame {
                LogOutput::StdOut { message } => stdout.extend_from_slice(&message),
                LogOutput::StdErr { message } => stderr.extend_from_slice(&message),
                other => return Err(io::Error::new(ErrorKind::InvalidData, format!("unexpected Docker log frame for container `{id}`: {other:?}"))),
            }
            Ok((stdout, stderr))
        })
        .await
}
