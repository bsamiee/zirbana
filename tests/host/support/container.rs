use core::time::Duration;
use std::io::{self, ErrorKind};

use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, HostConfig, HostConfigLogConfig, PortBinding};
use bollard::query_parameters::{CreateContainerOptions, LogsOptions};
use futures::TryStreamExt;
use tokio::time::timeout;
use zirbana_docker::containers::exec::{Exit, ExitCause};
use zirbana_docker::projects::warn;
use zirbana_docker::{Docker, DockerError};
use zirbana_docker_tests::Object;

use super::{own, paired, unique};

// --- [SERVERS] --------------------------------------------------------------------------

pub(crate) async fn published(docker: &Docker, purpose: &str, port: u16, body: ContainerCreateBody) -> Result<String, Box<dyn core::error::Error>> {
    let (name, exposed) = (unique(purpose), format!("{port}/tcp"));
    own(docker, &[Object::Named(&name)])?;
    let binding = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: None };
    let host = HostConfig { port_bindings: Some([(exposed.clone(), Some(vec![binding]))].into()), ..HostConfig::default() };
    let body = ContainerCreateBody { exposed_ports: Some(vec![exposed]), host_config: Some(host), ..body };
    docker.api().create_container(Some(CreateContainerOptions { name: Some(name.clone()), ..CreateContainerOptions::default() }), body).await?;
    docker.api().start_container(&name, None).await?;
    let ports = docker.api().inspect_container(&name, None).await?.network_settings.and_then(|settings| settings.ports).unwrap_or_default();
    let bound = ports.into_values().flatten().flatten().find_map(|held| held.host_port).ok_or_else(|| io::Error::other(format!("Docker published no port of `{name}`")))?;
    Ok(format!("127.0.0.1:{bound}"))
}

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
        let exit = exit_code(docker.wait_exit(&id, None).await)?;
        let inspect =
            async { docker.api().inspect_container(&id, None).await.map_err(io::Error::other)?.image.ok_or_else(|| io::Error::other(format!("Docker omitted the image ID of container `{id}`"))) };
        let (inspected, logs) = tokio::join!(inspect, output(docker, &id));
        let (image_id, (stdout, stderr)) = paired(inspected, logs, || [format!("inspect container `{id}`"), format!("read logs for container `{id}`")])?;
        Ok((image_id, exit, stdout, stderr))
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

// --- [WAIT] ----------------------------------------------------------------------------

pub(super) fn exit_code(outcome: Result<Exit, DockerError>) -> io::Result<i64> {
    match outcome {
        Ok(Exit { status, cause: Some(ExitCause::Engine(error)) }) => Err(io::Error::other(Error::DockerContainerWaitError { error, code: status })),
        Ok(Exit { status, .. }) => Ok(status),
        Err(source @ DockerError::Missing { .. }) => Err(io::Error::new(ErrorKind::UnexpectedEof, source)),
        Err(DockerError::Io(source)) => Err(source),
        Err(source) => Err(io::Error::other(source)),
    }
}
