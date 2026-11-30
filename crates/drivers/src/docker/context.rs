use core::time::Duration;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use bollard::body_full;
use bollard::container::{AttachContainerResults, LogOutput};
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerCreateResponse, ContainerWaitResponse, HostConfig, HostConfigLogConfig};
use bollard::query_parameters::{AttachContainerOptions, UploadToContainerOptions};
use futures::TryStreamExt as _;
use nonempty_collections::NEVec;
use tokio::time::error::Elapsed;
use tokio::{task, time};
use validated::Validated;
use zirbana_catalog::{Evaluation, REPO, reading};
use zirbana_plan::folder::{EngineHome, Own, kept};
use zirbana_planner::docker::{HELPER_WITHIN, helper_labels};
use zirbana_store::written;

use super::{Docker, archived, discarded, gone, pulled, warned};
use crate::{At, Call, DriverError, ssh};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn evaluated(docker: &Docker, home: EngineHome<'_>, evaluation: Evaluation<'_>) -> Result<Vec<u8>, NEVec<DriverError>> {
    let key = reading(&evaluation);
    let stored = kept(home, Own::Reading { key: &key });
    match fs_err::tokio::read(&stored).await {
        Ok(held) => return Ok(held),
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => {}
        Err(failed) => return Err(DriverError::from(failed).into()),
    }
    let Evaluation { image, files, workdir, command } = evaluation;
    let archive = archived(files.into_iter().map(|(path, bytes)| (Path::new(REPO).join(path), 0o644, 0, 0, bytes))).map_err(DriverError::from)?;
    if gone(docker.inspect_image(image).await)?.is_none() {
        pulled(docker, image, None, None).await?;
    }
    let host_config = HostConfig { log_config: Some(HostConfigLogConfig { typ: Some("none".to_owned()), config: None }), ..HostConfig::default() };
    let body = ContainerCreateBody {
        image: Some(image.to_owned()),
        cmd: Some(command.clone()),
        working_dir: Some(workdir),
        labels: Some(helper_labels(HELPER_WITHIN)),
        host_config: Some(host_config),
        ..ContainerCreateBody::default()
    };
    let ContainerCreateResponse { id, warnings } = docker.create_container(None, body).await.map_err(DriverError::from)?;
    warned(&id, warnings);
    let contained = async {
        let root = UploadToContainerOptions { path: "/".to_owned(), ..UploadToContainerOptions::default() };
        docker.upload_to_container(&id, Some(root), body_full(archive.into())).await?;
        let attached = AttachContainerOptions { stream: true, stdout: true, stderr: true, ..AttachContainerOptions::default() };
        let AttachContainerResults { output, input: _ } = docker.attach_container(&id, Some(attached)).await?;
        docker.start_container(&id, None).await?;
        let (printed, said) = output
            .try_fold((Vec::new(), Vec::new()), async |(mut printed, mut said), part| {
                match part {
                    LogOutput::StdOut { message } => printed.extend_from_slice(&message),
                    LogOutput::StdErr { message } => said.extend_from_slice(&message),
                    LogOutput::StdIn { message: _ } | LogOutput::Console { message: _ } => {}
                }
                Ok((printed, said))
            })
            .await?;
        let code = match docker.wait_container(&id, None).try_next().await {
            Ok(Some(ContainerWaitResponse { status_code, error: _ })) => status_code,
            Err(Error::DockerContainerWaitError { error: _, code }) => code,
            Ok(None) => return Err(DriverError::Unanswered { subject: id.clone() }),
            Err(failed) => return Err(failed.into()),
        };
        if code == 0 {
            return Ok(printed);
        }
        let line = ssh::spoken(command.iter().map(OsStr::new)).display().to_string();
        Err(DriverError::Exited { at: At::Container(image.to_owned()), command: line, status: code, said: String::from_utf8_lossy_owned(said) })
    };
    let within = Duration::from(HELPER_WITHIN);
    let ran = time::timeout(within, contained).await.map_err(|Elapsed { .. }| DriverError::Stalled { call: Call::Evaluation { image: image.to_owned() }, within }).flatten();
    let printed = Validated::from(ran).map2(Validated::from(discarded(docker, &id).await), |stdout, ()| stdout).ok()?;
    let writing = task::spawn_blocking(move || -> Result<Vec<u8>, DriverError> {
        written(&stored, Permissions::from_mode(0o644), printed.as_slice())?;
        Ok(printed)
    });
    Ok(writing.await.map_err(io::Error::from).map_err(DriverError::from)??)
}
