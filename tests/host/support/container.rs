use core::error::Error;
use core::pin::pin;
use core::time::Duration;

use bollard::container::LogOutput;
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, HostConfig, HostConfigLogConfig};
use bollard::query_parameters::{CreateContainerOptions, LogsOptions};
use futures::TryStreamExt;
use tokio::time::timeout;
use zirbana_docker::Docker;
use zirbana_docker::projects::warn;
use zirbana_docker_tests::Object;

use super::{own, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) async fn run_image(docker: &Docker, image: &str, command: &[&str]) -> Result<(u32, Vec<u8>, Vec<u8>), Box<dyn Error>> {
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
    timeout(Duration::from_secs(30), async {
        let ContainerCreateResponse { id, warnings } = docker.api().create_container(Some(options), body).await?;
        warn(&id, warnings);
        docker.launch(&id).await?;
        let exit = docker.wait_exit(&id, None).await?.status;
        let streams = LogsOptions { stdout: true, stderr: true, ..LogsOptions::default() };
        let mut logs = pin!(docker.api().logs(&id, Some(streams)));
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        while let Some(frame) = logs.try_next().await? {
            match frame {
                LogOutput::StdOut { message } => stdout.extend_from_slice(&message),
                LogOutput::StdErr { message } => stderr.extend_from_slice(&message),
                other => return Err(format!("unexpected Docker log frame for container `{id}`: {other:?}").into()),
            }
        }
        Ok::<_, Box<dyn Error>>((exit, stdout, stderr))
    })
    .await?
}
