//! An app's paths, "context" being Docker's word (`docs/ARCHITECTURE.md` section 02.2).
//!
//! A base's own tool runs in a container of its build image over the snapshot's manifests, and the catalog reads its output into the
//! closure of a uv or a .NET app (DESIGN 09.1).

use bollard::body_full;
use bollard::container::LogOutput;
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerCreateResponse};
use bollard::query_parameters::{CreateImageOptions, LogsOptions, RemoveContainerOptions, UploadToContainerOptions};
use futures::TryStreamExt as _;
use zirbana_catalog::Evaluation;

use super::{Docker, DriverError, gone, warned};

/// What `evaluation`'s command printed to its standard output in a container of its image on `docker`, with each of its files at
/// `/repo/<path>`.
///
/// The image is pulled by its digest where Docker holds it not. The files enter the created container as one archive, each entry mode
/// 0644, and the container is removed on every path once its output is read.
///
/// # Errors
/// Docker's, the registry's where the image is pulled, and a command that ends with a status other than 0, with what it printed to its
/// standard error.
pub async fn evaluated(docker: &Docker, evaluation: Evaluation<'_>) -> Result<Vec<u8>, DriverError> {
    let Evaluation { image, files, workdir, command } = evaluation;
    if gone(docker.inspect_image(image).await)?.is_none() {
        let options = CreateImageOptions { from_image: Some(image.to_owned()), ..CreateImageOptions::default() };
        docker.create_image(Some(options), None, None).try_for_each(async |_| Ok(())).await.map_err(|source| DriverError::Registry { image: image.to_owned(), source })?;
    }
    let body = ContainerCreateBody { image: Some(image.to_owned()), cmd: Some(command.clone()), working_dir: Some(workdir), ..ContainerCreateBody::default() };
    let ContainerCreateResponse { id, warnings } = docker.create_container(None, body).await?;
    warned(&id, warnings);
    let ran = async {
        let mut archive = tar::Builder::new(Vec::new());
        for (path, bytes) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(u64::try_from(bytes.len()).map_err(std::io::Error::other)?);
            header.set_mode(0o644);
            archive.append_data(&mut header, format!("repo/{path}"), bytes)?;
        }
        let root = UploadToContainerOptions { path: "/".to_owned(), ..UploadToContainerOptions::default() };
        docker.upload_to_container(&id, Some(root), body_full(archive.into_inner()?.into())).await?;
        docker.start_container(&id, None).await?;
        let ended = docker.wait_container(&id, None).try_fold(0, async |_, answer| Ok(answer.status_code)).await;
        let code = ended.or_else(|error| match error {
            Error::DockerContainerWaitError { error: _, code } => Ok(code),
            error => Err(error),
        })?;
        let logs = docker.logs(&id, Some(LogsOptions { stdout: true, stderr: true, ..LogsOptions::default() }));
        let (printed, said) = logs
            .try_fold((Vec::new(), Vec::new()), async |(mut printed, mut said), output| {
                match output {
                    LogOutput::StdOut { message } => printed.extend_from_slice(&message),
                    LogOutput::StdErr { message } => said.extend_from_slice(&message),
                    LogOutput::StdIn { message: _ } | LogOutput::Console { message: _ } => {}
                }
                Ok((printed, said))
            })
            .await?;
        (code == 0).then_some(printed).ok_or_else(|| DriverError::Evaluated { image: image.to_owned(), command: command.join(" "), code, said: String::from_utf8_lossy(&said).into_owned() })
    };
    let printed = ran.await;
    let removed = docker.remove_container(&id, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await;
    let printed = printed?;
    removed?;
    Ok(printed)
}
