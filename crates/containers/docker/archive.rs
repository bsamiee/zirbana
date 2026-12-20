use std::io;
use std::path::Path;

use bollard::body_full;
use bollard::errors::Error;
use bollard::models::ExecConfig;
use bollard::query_parameters::{DownloadFromContainerOptions, UploadToContainerOptions};
use camino::Utf8Path;
use futures::{StreamExt, TryStreamExt, stream};
use smol_tar::{TarEntry, TarReader};
use tar::{Builder, Header};
use tokio::io::AsyncReadExt;
use tokio_util::io::StreamReader;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::error::DockerError;
use crate::rollout::{gone, inspect_container, physical};
use crate::endpoint::Docker;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn archived<'bytes, P>(entries: impl IntoIterator<Item = (P, u32, u32, u32, &'bytes [u8])>) -> io::Result<Vec<u8>>
where P: AsRef<Path> {
    let mut archive = Builder::new(Vec::new());
    for (path, mode, uid, gid, bytes) in entries {
        let mut header = Header::new_gnu();
        let block = header.as_bytes().len();
        header.set_size(u64::try_from(bytes.len()).map_err(io::Error::other)?);
        header.set_mode(mode);
        header.set_uid(uid.into());
        header.set_gid(gid.into());
        archive.get_mut().try_reserve(bytes.len().next_multiple_of(block) + 3 * block).map_err(io::Error::other)?;
        archive.append_data(&mut header, path, bytes)?;
    }
    archive.into_inner()
}

pub async fn read(docker: &Docker, container: &str, path: &str) -> Result<Option<Vec<u8>>, DockerError> {
    let options = DownloadFromContainerOptions { path: path.to_owned() };
    let mut download = docker.download_from_container(container, Some(options));
    let unarchived = || DockerError::Unarchived { container: container.to_owned(), path: path.to_owned() };
    match gone(download.try_next().await)? {
        None => Ok(None),
        Some(None) => Err(unarchived()),
        Some(Some(first)) => {
            let mut input = StreamReader::new(stream::iter([Ok(first)]).chain(download).map_err(io::Error::other));
            let parsed = async {
                let mut archive = TarReader::new(&mut input);
                match archive.try_next().await? {
                    Some(TarEntry::File(mut file)) => {
                        let mut bytes = Vec::new();
                        file.read_to_end(&mut bytes).await?;
                        drop(file);
                        Ok(archive.try_next().await?.is_none().then_some(bytes))
                    }
                    Some(TarEntry::Link(_) | TarEntry::Symlink(_) | TarEntry::Directory(_) | TarEntry::Device(_) | TarEntry::Fifo(_)) | None => Ok(None),
                }
            }
            .await;
            let drained = tokio::io::copy(&mut input, &mut tokio::io::sink()).await;
            match parsed.and_then(|bytes| drained.map(|_| bytes)).map_err(io::Error::downcast::<Error>) {
                Ok(Some(bytes)) => Ok(Some(bytes)),
                Ok(None) => Err(unarchived()),
                Err(error) => Err(error.map_or_else(DockerError::from, DockerError::from)),
            }
        }
    }
}

pub async fn written(docker: &Docker, container: &str, path: &str, (uid, gid): (u32, u32), bytes: &[u8]) -> Result<(), DockerError> {
    let held = inspect_container(docker, container).await?.ok_or_else(|| DockerError::Unanswered { subject: container.to_owned() })?;
    let id = physical(&held, container)?.to_owned();
    let destination = Utf8Path::new("/").join(path);
    let staged = destination.with_file_name(format!(".{}.staged", Uuid::new_v4().simple()));
    let archive = archived([(staged.strip_prefix("/").unwrap_or(&staged), 0o600, uid, gid, bytes)])?;
    let docker = docker.clone();
    let canceled = CancellationToken::new();
    let _cancel = canceled.clone().drop_guard();
    tokio::spawn(async move {
        if canceled.is_cancelled() {
            return Ok(());
        }
        let root = UploadToContainerOptions { path: "/".to_owned(), ..UploadToContainerOptions::default() };
        let exec = |cmd| ExecConfig { user: Some("0".to_owned()), cmd: Some(cmd), ..ExecConfig::default() };
        let uploaded = docker.upload_to_container(&id, Some(root), body_full(archive.into())).await;
        let staged = staged.as_str();
        let moved = match uploaded {
            Ok(()) if !canceled.is_cancelled() => {
                let command = exec(vec!["mv".to_owned(), "-fT".to_owned(), "--".to_owned(), staged.to_owned(), destination.into_string()]);
                docker.output(&id, command).await.map(|_| Some(()))
            }
            Ok(()) => Ok(None),
            Err(error) => Err(error.into()),
        };
        match moved {
            Ok(Some(())) => Ok(()),
            outcome => {
                let command = exec(["rm", "-f", "--", staged].map(str::to_owned).into());
                let cleanup = docker.output(&id, command).await.map(drop).inspect_err(|failure| {
                    tracing::warn!(container = %id, %staged, error = %failure, "could not remove the staged container file");
                });
                outcome.map(drop).and(cleanup)
            }
        }
    })
    .await
    .map_err(io::Error::from)?
}
