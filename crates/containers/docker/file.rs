use core::future::{poll_fn, ready};
use core::iter;
use core::mem::take;
use std::io::{self, Cursor};
use std::path::Path;

use bollard::errors::Error;
use bollard::models::ExecConfig;
use bollard::query_parameters::{DownloadFromContainerOptions, UploadToContainerOptions};
use bollard::{body_full, body_try_stream};
use camino::Utf8Path;
use futures::channel::mpsc;
use futures::future::{OptionFuture, join, lazy};
use futures::{StreamExt, TryStreamExt, stream};
use hyper::body::Bytes;
use smol_tar::{TarEntry, TarReader};
use tar::{Builder, Header};
use tokio_util::io::StreamReader;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::DockerError;
use crate::convergence::gone;
use crate::endpoint::Docker;

// --- [CONSTANTS] -----------------------------------------------------------------------

const BLOCK: usize = size_of::<Header>();
const CHUNK: usize = 128 * BLOCK;
const ZEROS: [u8; 3 * BLOCK] = [0; 3 * BLOCK];

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn archived<'bytes, P>(entries: impl IntoIterator<Item = (P, u32, u32, u32, &'bytes [u8])>) -> io::Result<Vec<u8>>
where P: AsRef<Path> {
    let mut entries = entries.into_iter();
    let mut archive = iter::from_fn(|| entries.next().map(|entry| (entry, entries.size_hint().1 == Some(0)))).try_fold(Vec::new(), |mut archive, ((path, mode, uid, gid, bytes), last)| {
        let size = u64::try_from(bytes.len()).map_err(io::Error::other)?;
        let (prefix, header) = encoded_header(path.as_ref(), mode, uid, gid, size)?;
        let padded = bytes.len().checked_next_multiple_of(BLOCK).ok_or(io::ErrorKind::InvalidInput)?;
        let needed = prefix.len().checked_add(3 * BLOCK).and_then(|head| head.checked_add(padded)).ok_or(io::ErrorKind::InvalidInput)?;
        if last { archive.try_reserve_exact(needed) } else { archive.try_reserve(needed) }.map_err(io::Error::other)?;
        archive.extend_from_slice(&prefix);
        archive.extend_from_slice(header.as_bytes());
        archive.extend_from_slice(bytes);
        archive.resize(archive.len() + (padded - bytes.len()), 0);
        Ok::<_, io::Error>(archive)
    })?;
    archive.try_reserve_exact(2 * BLOCK).map_err(io::Error::other)?;
    archive.resize(archive.len() + 2 * BLOCK, 0);
    Ok(archive)
}

pub async fn read(docker: &Docker, container: &str, path: &str) -> Result<Option<Vec<u8>>, DockerError> {
    let mut download = docker.download_from_container(container, Some(DownloadFromContainerOptions { path: path.to_owned() }));
    let unarchived = || DockerError::Unarchived { container: container.to_owned(), path: path.to_owned() };
    match gone(download.try_next().await)? {
        None => Ok(None),
        Some(None) => Err(unarchived()),
        Some(Some(first)) => {
            let mut input = StreamReader::new(stream::iter([Ok(first)]).chain(download).map_err(io::Error::other));
            let parsed = async {
                match TarReader::new(&mut input).try_next().await? {
                    Some(TarEntry::File(mut file)) => {
                        let size = usize::try_from(file.size()).map_err(io::Error::other)?;
                        let mut bytes = Vec::new();
                        bytes.try_reserve_exact(size).map_err(io::Error::other)?;
                        tokio::io::copy_buf(&mut file, &mut bytes).await?;
                        Ok(Some(bytes))
                    }
                    Some(_) => Ok(Some(Vec::new())),
                    None => Ok(None),
                }
            }
            .await;
            let drained = input.into_inner().try_for_each(async |_| Ok(())).await;
            match drained.and(parsed).map_err(io::Error::downcast::<Error>) {
                Ok(Some(bytes)) => Ok(Some(bytes)),
                Ok(None) => Err(unarchived()),
                Err(error) => Err(error.map_or_else(DockerError::from, DockerError::from)),
            }
        }
    }
}

pub async fn written(docker: &Docker, container: &str, path: &str, (uid, gid): (u32, u32), bytes: &[u8]) -> Result<(), DockerError> {
    async fn push(sender: &mut mpsc::Sender<Bytes>, chunk: impl FnOnce() -> Bytes) -> Result<(), mpsc::SendError> {
        poll_fn(|context| sender.poll_ready(context)).await?;
        sender.start_send(chunk())
    }
    let destination = Utf8Path::new("/").join(path);
    let staged = destination.with_file_name(format!(".{}.staged", Uuid::new_v4().simple()));
    let relative = staged.strip_prefix("/").unwrap_or(&staged);
    let size = u64::try_from(bytes.len()).map_err(io::Error::other)?;
    let (prefix, header) = encoded_header(relative.as_std_path(), 0o600, uid, gid, size)?;
    let padded = bytes.len().checked_next_multiple_of(BLOCK).ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let pad = padded - bytes.len();
    let head_len = prefix.len() + BLOCK;
    let (lead, rest) = bytes.split_at(bytes.len().min(CHUNK.saturating_sub(head_len)));
    let tail_len = if rest.is_empty() { pad + 2 * BLOCK } else { 0 };
    let mut head = Vec::new();
    head.try_reserve_exact(head_len + lead.len() + tail_len).map_err(io::Error::other)?;
    head.extend_from_slice(&prefix);
    head.extend_from_slice(header.as_bytes());
    head.extend_from_slice(lead);
    head.resize(head.len() + tail_len, 0);
    let canceled = CancellationToken::new();
    let (mut streaming, body) = if rest.is_empty() {
        (None, body_full(head.into()))
    } else {
        let (sender, receiver) = mpsc::channel(1);
        let aborted = canceled.clone();
        let tail = stream::once(lazy(move |_| aborted.is_cancelled().then(|| Err(io::Error::from(io::ErrorKind::Interrupted))))).filter_map(ready);
        (Some((sender, head)), body_try_stream(receiver.map(Ok).chain(tail)))
    };
    let _cancel = canceled.clone().drop_guard();
    let (docker, container) = (docker.clone(), container.to_owned());
    let task = tokio::spawn(async move {
        if canceled.is_cancelled() {
            Ok(())
        } else {
            let root = UploadToContainerOptions { path: "/".to_owned(), ..UploadToContainerOptions::default() };
            let exec = |cmd| ExecConfig { user: Some("0".to_owned()), cmd: Some(cmd), ..ExecConfig::default() };
            let uploaded = docker.upload_to_container(&container, Some(root), body).await;
            let staged = staged.as_str();
            let moved = match uploaded {
                Ok(()) if !canceled.is_cancelled() => {
                    let command = exec(vec!["mv".to_owned(), "-fT".to_owned(), "--".to_owned(), staged.to_owned(), destination.into_string()]);
                    docker.output(&container, command).await.map(|_| Some(()))
                }
                Ok(()) => Ok(None),
                Err(error) => Err(error.into()),
            };
            match moved {
                Ok(Some(())) => Ok(()),
                outcome => {
                    let command = exec(["rm", "-f", "--", staged].map(str::to_owned).into());
                    let cleanup = docker.output(&container, command).await.map(drop).inspect_err(|failure| {
                        tracing::warn!(%container, %staged, error = %failure, "could not remove the staged container file");
                    });
                    outcome.map(drop).and(cleanup)
                }
            }
        }
    });
    let feed = OptionFuture::from(streaming.as_mut().map(async |(sender, opening)| {
        let first = Bytes::from(take(opening));
        let trailer = ZEROS.get(..pad + 2 * BLOCK).unwrap_or(&ZEROS);
        let sent = async {
            push(sender, || first).await?;
            let active = stream::iter(rest.chunks(CHUNK)).map(Ok).try_fold(&mut *sender, async |active, chunk| push(active, || Bytes::copy_from_slice(chunk)).await.map(|()| active)).await?;
            push(active, || Bytes::from_static(trailer)).await
        }
        .await;
        drop(sent);
        sender.close_channel();
    }));
    let (_, outcome) = join(feed, task).await;
    outcome.map_err(io::Error::from)?
}

fn encoded_header(path: &Path, mode: u32, uid: u32, gid: u32, size: u64) -> io::Result<(Vec<u8>, Header)> {
    let mut header = Header::new_gnu();
    let prefix = match header.set_path(path) {
        Ok(()) => Vec::new(),
        Err(_) => {
            header = Header::new_gnu();
            let mut builder = Builder::new(Cursor::new(Vec::new()));
            builder.append_writer(&mut header, path)?.finish()?;
            let mut prefix = builder.into_inner()?.into_inner();
            prefix.truncate(prefix.len().saturating_sub(3 * BLOCK));
            prefix
        }
    };
    header.set_size(size);
    header.set_mode(mode);
    header.set_uid(uid.into());
    header.set_gid(gid.into());
    header.set_cksum();
    Ok((prefix, header))
}
