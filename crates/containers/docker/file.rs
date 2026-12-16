use std::io;
use std::io::Read as _;
use std::path::Path;

use bollard::body_full;
use bollard::exec::{CreateExecResults, StartExecResults};
use bollard::models::ExecConfig;
use bollard::query_parameters::{DownloadFromContainerOptions, UploadToContainerOptions};
use futures::TryStreamExt as _;

use crate::convergence::gone;
use crate::endpoint::Docker;
use crate::{At, DockerError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn archived<'bytes, P>(entries: impl IntoIterator<Item = (P, u32, u32, u32, &'bytes [u8])>) -> io::Result<Vec<u8>>
where P: AsRef<Path> {
    let archive = entries.into_iter().try_fold(tar::Builder::new(Vec::new()), |mut archive, (path, mode, uid, gid, bytes)| {
        let mut header = tar::Header::new_gnu();
        header.set_size(u64::try_from(bytes.len()).map_err(io::Error::other)?);
        header.set_mode(mode);
        header.set_uid(uid.into());
        header.set_gid(gid.into());
        archive.append_data(&mut header, path, bytes)?;
        Ok::<_, io::Error>(archive)
    })?;
    archive.into_inner()
}

pub async fn read(docker: &Docker, container: &str, path: &str) -> Result<Option<Vec<u8>>, DockerError> {
    let options = DownloadFromContainerOptions { path: path.to_owned() };
    gone(docker.download_from_container(container, Some(options)).map_ok(|chunk| chunk.to_vec()).try_concat().await)?
        .map(|archive| {
            let mut archive = tar::Archive::new(archive.as_slice());
            let mut entry = archive.entries()?.next().ok_or_else(|| DockerError::Unarchived { container: container.to_owned(), path: path.to_owned() })??;
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            Ok(bytes)
        })
        .transpose()
}

pub async fn written(docker: &Docker, container: &str, path: &str, (uid, gid): (u32, u32), bytes: &[u8]) -> Result<(), DockerError> {
    async fn executed(docker: &Docker, container: &str, command: &[&str]) -> Result<(), DockerError> {
        let config = ExecConfig { attach_stderr: Some(true), user: Some("0".to_owned()), cmd: Some(command.iter().map(|&word| word.to_owned()).collect()), ..ExecConfig::default() };
        let CreateExecResults { id } = docker.create_exec(container, config).await?;
        let output = match docker.start_exec(&id, None).await? {
            StartExecResults::Attached { output, input: _ } => Ok(output),
            StartExecResults::Detached => Err(DockerError::Unanswered { subject: id.clone() }),
        }?;
        let said = output.map_ok(|logged| logged.into_bytes().to_vec()).try_concat().await?;
        let line = || format!("{command:?}");
        match docker.inspect_exec(&id).await?.exit_code {
            Some(0) => Ok(()),
            Some(status) => Err(DockerError::Exited { at: At::Container(container.to_owned()), command: line(), status, said: String::from_utf8_lossy_owned(said) }),
            None => Err(DockerError::Unanswered { subject: id }),
        }
    }
    let staged = format!("{path}.staged");
    let archive = archived([(staged.trim_start_matches('/'), 0o600, uid, gid, bytes)])?;
    let root = UploadToContainerOptions { path: "/".to_owned(), ..UploadToContainerOptions::default() };
    docker.upload_to_container(container, Some(root), body_full(archive.into())).await?;
    executed(docker, container, &["mv", "-f", &staged, path]).await
}
