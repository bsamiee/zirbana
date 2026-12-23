use std::io;

use bollard::body_try_stream;
use bollard::container::PathStatResponse;
use bollard::errors::Error;
use bollard::models::ExecConfig;
use bollard::query_parameters::{ContainerArchiveInfoOptions, DownloadFromContainerOptions, UploadToContainerOptions};
use futures::{StreamExt, TryStreamExt, future, stream};
use secrecy::{ExposeSecret, SecretSlice};
use smol_tar::{TarEntry, TarReader, TarRegularFile, TarWriter};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, BufReader, DuplexStream, duplex};
use tokio::sync::oneshot;
use tokio_util::io::{ReaderStream, StreamReader};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::client::{Docker, joined};
use crate::containers::id_of;
use crate::errors::{DockerError, found};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct File<'file> {
    pub path: &'file str,
    pub mode: u32 = 0o600,
    pub uid: u32 = 0,
    pub gid: u32 = 0,
    pub content: &'file [u8],
}

#[derive(Debug, Clone, Copy)]
pub enum WriteMode {
    PreserveOr(u32),
    Set(u32),
}

#[derive(Debug, Clone)]
pub struct Upload {
    pub path: String,
    pub mode: u32 = 0o600,
    pub uid: u32 = 0,
    pub gid: u32 = 0,
    pub bytes: SecretSlice<u8>,
}

impl PartialEq for Upload {
    fn eq(&self, other: &Self) -> bool { (&self.path, self.mode, self.uid, self.gid, self.bytes.expose_secret()) == (&other.path, other.mode, other.uid, other.gid, other.bytes.expose_secret()) }
}

impl Upload {
    pub(crate) fn file(&self) -> File<'_> {
        let Self { path, mode, uid, gid, bytes } = self;
        File { path, mode: *mode, uid: *uid, gid: *gid, content: bytes.expose_secret() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn file_status(&self, container: &str, path: &str) -> Result<Option<PathStatResponse>, DockerError> {
        found(self.api().get_container_archive_info(container, Some(ContainerArchiveInfoOptions { path: path.to_owned() })).await)
    }

    pub async fn upload(&self, container: &str, uploads: &[Upload]) -> Result<(), DockerError> {
        if uploads.is_empty() { Ok(()) } else { self.put_files(container, "/", uploads.iter().map(Upload::file)).await }
    }

    pub async fn read_file(&self, container: &str, path: &str, limit: usize) -> Result<Option<Vec<u8>>, DockerError> {
        let observed = self.file_status(container, path).await?;
        match observed {
            Some(held) if plain(&held) && usize::try_from(held.size).is_ok_and(|size| size <= limit) => read_archive(self, container, path, limit).await,
            Some(held) if plain(&held) => Err(DockerError::OutputLimit { container: format!("{container}:{path}"), limit }),
            Some(_) => Err(DockerError::NotRegularFile { container: container.to_owned(), path: path.to_owned() }),
            None => Ok(None),
        }
    }

    pub async fn download_archive(&self, container: &str, path: &str, output: &mut (impl AsyncWrite + Unpin)) -> Result<u64, DockerError> {
        let download = self.api().download_from_container(container, Some(DownloadFromContainerOptions { path: path.to_owned() })).map_err(io::Error::other);
        let mut input = StreamReader::new(download);
        tokio::io::copy(&mut input, output).await.map_err(classify)
    }

    pub async fn upload_archive(&self, container: &str, root: &str, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<(), DockerError> {
        let options = UploadToContainerOptions { path: root.to_owned(), no_overwrite_dir_non_dir: Some("true".to_owned()), ..UploadToContainerOptions::default() };
        Ok(self.api().upload_to_container(container, Some(options), body_try_stream(ReaderStream::new(archive))).await?)
    }

    pub async fn put_files<'file>(&self, container: &str, root: &str, files: impl IntoIterator<Item = File<'file>, IntoIter: Send> + Send) -> Result<(), DockerError> {
        let (reader, write) = archive(files)?;
        let (written, uploaded) = future::join(write, self.upload_archive(container, root, reader)).await;
        transferred(written, uploaded)
    }

    pub async fn replace_file(&self, container: &str, entry: File<'_>, mode: WriteMode) -> Result<(), DockerError> { replace(self, container, entry, mode).await }
}

fn archive<'file>(files: impl IntoIterator<Item = File<'file>>) -> Result<(DuplexStream, impl Future<Output = Result<(), DockerError>>), DockerError> {
    let entries = files
        .into_iter()
        .map(|File { path, mode, uid, gid, content }| {
            let path = relative(path).ok_or_else(|| DockerError::InvalidPath { path: path.to_owned() })?;
            let size = u64::try_from(content.len()).map_err(io::Error::other)?;
            Ok(TarRegularFile::new(path, size, content).with_mode(mode).with_uid(uid).with_gid(gid))
        })
        .collect::<Result<Vec<_>, DockerError>>()?;
    let (reader, writer) = duplex(64 * 1024);
    let write = async move {
        let mut archive = TarWriter::new(writer);
        for file in entries {
            archive.write(TarEntry::File(file)).await?;
        }
        Ok::<_, DockerError>(archive.finish().await?)
    };
    Ok((reader, write))
}

fn transferred(written: Result<(), DockerError>, uploaded: Result<(), DockerError>) -> Result<(), DockerError> {
    match (written, uploaded) {
        (Err(DockerError::Io(pipe)), Err(failure)) if pipe.kind() == io::ErrorKind::BrokenPipe => Err(failure),
        (written, uploaded) => DockerError::cleaned(uploaded, written),
    }
}

fn relative(path: &str) -> Option<&str> {
    let relative = path.trim_start_matches('/');
    (!relative.contains('\0') && relative.split('/').all(|part| !part.is_empty() && part != "." && part != "..")).then_some(relative)
}

const fn plain(stat: &PathStatResponse) -> bool {
    const GO_FILE_TYPE: u32 = (1 << 31) | (1 << 27) | (1 << 26) | (1 << 25) | (1 << 24) | (1 << 21) | (1 << 19);
    stat.link_target.is_empty() && stat.file_mode & GO_FILE_TYPE == 0
}

const fn posix_mode(mode: u32) -> u32 { (mode & 0o777) | ((mode >> 12) & 0o6000) | ((mode >> 11) & 0o1000) }

async fn read_archive(docker: &Docker, container: &str, path: &str, limit: usize) -> Result<Option<Vec<u8>>, DockerError> {
    let options = DownloadFromContainerOptions { path: path.to_owned() };
    let mut download = docker.api().download_from_container(container, Some(options));
    let unarchived = || DockerError::NotRegularFile { container: container.to_owned(), path: path.to_owned() };
    match found(download.try_next().await)? {
        None => Ok(None),
        Some(None) => Err(unarchived()),
        Some(Some(first)) => {
            let mut input = BufReader::new(StreamReader::new(stream::iter([Ok(first)]).chain(download).map_err(io::Error::other)));
            let parsed = async {
                let mut archive = TarReader::new(&mut input);
                match archive.try_next().await? {
                    Some(TarEntry::File(mut file)) => {
                        let size = usize::try_from(file.size())
                            .ok()
                            .filter(|&size| size <= limit)
                            .ok_or_else(|| io::Error::other(DockerError::OutputLimit { container: format!("{container}:{path}"), limit }))?;
                        let mut bytes = Vec::new();
                        bytes.try_reserve_exact(size).map_err(io::Error::other)?;
                        let copied = file.read_to_end(&mut bytes).await?;
                        drop(file);
                        Ok((copied == size && archive.try_next().await?.is_none()).then_some(bytes))
                    }
                    Some(TarEntry::Link(_) | TarEntry::Symlink(_) | TarEntry::Directory(_) | TarEntry::Device(_) | TarEntry::Fifo(_)) | None => Ok(None),
                }
            }
            .await;
            match parsed {
                Ok(Some(bytes)) => {
                    tokio::io::copy(&mut input, &mut tokio::io::sink()).await.map_err(classify)?;
                    Ok(Some(bytes))
                }
                Ok(None) => Err(unarchived()),
                Err(source) => Err(classify(source)),
            }
        }
    }
}

fn classify(source: io::Error) -> DockerError { source.downcast::<DockerError>().unwrap_or_else(|other| other.downcast::<Error>().map_or_else(DockerError::from, DockerError::from)) }

async fn replace(docker: &Docker, container: &str, entry: File<'_>, mode: WriteMode) -> Result<(), DockerError> {
    let File { path, uid, gid, content, .. } = entry;
    let destination = format!("/{}", relative(path).ok_or_else(|| DockerError::InvalidPath { path: path.to_owned() })?);
    let held = docker.container(container).await?.ok_or_else(|| DockerError::missing(container))?;
    let id = id_of(&held)?.to_owned();
    let (directory, _) = destination.rsplit_once('/').ok_or_else(|| DockerError::InvalidPath { path: path.to_owned() })?;
    let staged = format!("{directory}/.{}.staged", Uuid::new_v4().simple());
    let current = docker.file_status(&id, &destination).await?;
    match current.as_ref() {
        Some(current) if !plain(current) => return Err(DockerError::NotRegularFile { container: id, path: destination }),
        _ => (),
    }
    let mode = match mode {
        WriteMode::Set(mode) => mode,
        WriteMode::PreserveOr(fallback) => current.map_or(fallback, |current| posix_mode(current.file_mode)),
    };
    let (reader, write) = archive([File { path: &staged, mode, uid, gid, content }])?;
    let staged = staged.clone();
    let (complete, ready) = oneshot::channel::<bool>();
    let docker = docker.clone();
    let canceled = CancellationToken::new();
    let _cancel = canceled.clone().drop_guard();
    let task = tokio::spawn(async move {
        if canceled.is_cancelled() {
            return Ok(());
        }
        let exec = |cmd| ExecConfig { user: Some("0".to_owned()), cmd: Some(cmd), ..ExecConfig::default() };
        let uploaded = docker.upload_archive(&id, "/", reader).await;
        let staged = staged.as_str();
        let moved = match uploaded {
            Ok(()) if ready.await.unwrap_or(false) && !canceled.is_cancelled() => {
                let command = exec(vec!["mv".to_owned(), "-fT".to_owned(), "--".to_owned(), staged.to_owned(), destination]);
                docker.output(&id, command).await.map(|_| Some(()))
            }
            Ok(()) => Ok(None),
            Err(error) => Err(error),
        };
        match moved {
            Ok(Some(())) => Ok(()),
            outcome => {
                let command = exec(["rm", "-f", "--", staged].map(str::to_owned).into());
                let cleanup = docker.output(&id, command).await.map(drop).inspect_err(|failure| {
                    tracing::warn!(container = %id, %staged, error = %failure, "could not remove the staged container file");
                });
                DockerError::cleaned(outcome.map(drop), cleanup)
            }
        }
    });
    let written = write.await;
    complete.send(written.is_ok()).unwrap_or_default();
    transferred(written, joined(task.await)?)
}
