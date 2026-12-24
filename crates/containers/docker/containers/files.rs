use std::io;

use bollard::body_try_stream;
use bollard::container::PathStatResponse;
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig};
use bollard::query_parameters::{ContainerArchiveInfoOptions, DownloadFromContainerOptions, UploadToContainerOptions};
use futures::{StreamExt, TryStreamExt, future, stream};
use secrecy::{ExposeSecret, SecretSlice};
use smol_tar::{TarEntry, TarReader, TarRegularFile, TarWriter};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, BufReader, DuplexStream, duplex};
use tokio_util::io::{ReaderStream, StreamReader};
use uuid::Uuid;

use crate::client::{Docker, joined};
use crate::containers::exec::Limits;
use crate::containers::health::probe_image;
use crate::containers::id_of;
use crate::containers::temporary::Temporary;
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

#[derive(Debug, Clone)]
pub struct Upload {
    pub path: String,
    pub mode: u32 = 0o600,
    pub uid: u32 = 0,
    pub gid: u32 = 0,
    pub bytes: SecretSlice<u8>,
    pub on_change: UploadChange = UploadChange::Recreate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadChange {
    Recreate,
    Keep,
}

impl PartialEq for Upload {
    fn eq(&self, other: &Self) -> bool {
        (&self.path, self.mode, self.uid, self.gid, self.bytes.expose_secret(), self.on_change) == (&other.path, other.mode, other.uid, other.gid, other.bytes.expose_secret(), other.on_change)
    }
}

impl Upload {
    pub(crate) fn file(&self) -> File<'_> {
        let Self { path, mode, uid, gid, bytes, .. } = self;
        File { path, mode: *mode, uid: *uid, gid: *gid, content: bytes.expose_secret() }
    }
}

const ARCHIVE_BUFFER: usize = 64 * 1024;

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
        Ok(self.api().upload_to_container(container, Some(options), body_try_stream(ReaderStream::with_capacity(archive, ARCHIVE_BUFFER))).await?)
    }

    pub async fn put_files<'file>(&self, container: &str, root: &str, files: impl IntoIterator<Item = File<'file>, IntoIter: Send> + Send) -> Result<(), DockerError> {
        let (reader, write) = archive(files)?;
        let (written, uploaded) = future::join(write, self.upload_archive(container, root, reader)).await;
        transferred(written, uploaded)
    }

    pub async fn replace_file(&self, container: &str, File { path, mode, uid, gid, content }: File<'_>) -> Result<(), DockerError> {
        let destination = format!("/{}", relative(path).ok_or_else(|| DockerError::InvalidPath { path: path.to_owned() })?);
        let id = id_of(&self.container(container).await?.ok_or_else(|| DockerError::missing(container))?)?.to_owned();
        let mode = match self.file_status(&id, &destination).await? {
            Some(held) if plain(&held) => posix_mode(held.file_mode),
            Some(_) => return Err(DockerError::NotRegularFile { container: id, path: destination }),
            None => mode,
        };
        let (folder, _) = destination.rsplit_once('/').unwrap_or_default();
        let staged = format!("{folder}/.{}.staged", Uuid::new_v4().simple());
        let (docker, content) = (self.clone(), content.to_vec());
        joined(
            tokio::spawn(async move {
                let replaced = async {
                    docker.put_files(&id, "/", [File { path: &staged, mode, uid, gid, content: &content }]).await?;
                    docker.move_files(&id, &["mv", "-fT", "--"], &[&staged, &destination]).await
                };
                match replaced.await {
                    Ok(()) => Ok(()),
                    failed => DockerError::cleaned(failed, docker.move_files(&id, &["rm", "-f", "--"], &[&staged]).await),
                }
            })
            .await,
        )?
    }

    async fn move_files(&self, container: &str, command: &[&str], paths: &[&str]) -> Result<(), DockerError> {
        const ROOT: &str = "/proc/1/root";
        const NOT_FOUND: [i64; 2] = [126, 127];
        let words = |root: &str| command.iter().map(|&word| word.to_owned()).chain(paths.iter().map(|path| format!("{root}{path}"))).collect::<Vec<_>>();
        let own = ExecConfig { user: Some("0".to_owned()), cmd: Some(words("")), ..ExecConfig::default() };
        match self.output(container, own).await {
            Err(DockerError::Exited { status, .. }) if NOT_FOUND.contains(&status) => {
                let image = self.acquire(&probe_image()?, None).await?.id.to_string();
                let host = HostConfig { pid_mode: Some(format!("container:{container}")), cap_add: Some(vec!["SYS_PTRACE".to_owned()]), ..HostConfig::default() };
                let body = ContainerCreateBody { image: Some(image), user: Some("0".to_owned()), entrypoint: Some(words(ROOT)), host_config: Some(host), ..ContainerCreateBody::default() };
                let helper = Temporary::create(self, body, None).await?;
                let moved = async { helper.run(Limits { .. }).await?.success(container, words("").join(" ")) }.await;
                DockerError::cleaned(moved.map(drop), helper.close().await)
            }
            moved => moved.map(drop),
        }
    }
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
    let (reader, writer) = duplex(ARCHIVE_BUFFER);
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
