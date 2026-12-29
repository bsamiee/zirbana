use core::slice;
use std::io;

use bollard::models::{ExecConfig, HostConfig};
use bollard::query_parameters::{ContainerArchiveInfoOptions, DownloadFromContainerOptions, UploadToContainerOptions};
use bollard::{body_try_stream, container::PathStatResponse};
use futures::{TryStreamExt, future};
use secrecy::{ExposeSecret, SecretSlice};
use tar::{Archive, Builder, Header};
use tokio::fs::File;
use tokio::io::{AsyncBufRead, AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, copy_buf, repeat};
use tokio_util::io::{ReaderStream, StreamReader};
use uuid::Uuid;
use zirbana_terminal::process::{CommandError, ExitStatus, line};

use crate::client::{Docker, within};
use crate::containers::exec::Limits;
use crate::containers::{id_of, is_active, temporary};
use crate::errors::{DockerError, allow_missing};
use crate::projects::Namespace;

// --- [VALUES] --------------------------------------------------------------------------

const ARCHIVE_BUFFER: usize = 64 * 1024;
const FILE_MODE: u32 = 0o600;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Upload {
    pub path: String,
    pub mode: u32 = FILE_MODE,
    pub uid: u32 = 0,
    pub gid: u32 = 0,
    pub bytes: SecretSlice<u8>,
    pub on_change: UploadChange = UploadChange::Recreate,
    pub exclusive: bool = false,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadChange {
    Recreate,
    Keep,
}

impl PartialEq for Upload {
    fn eq(&self, other: &Self) -> bool {
        fn stated(Upload { path, mode, uid, gid, bytes, on_change, exclusive }: &Upload) -> (&str, [u32; 3], &[u8], UploadChange, bool) {
            (path, [*mode, *uid, *gid], bytes.expose_secret(), *on_change, *exclusive)
        }
        stated(self) == stated(other)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn file_status(&self, container: &str, path: &str) -> Result<Option<PathStatResponse>, DockerError> {
        allow_missing(self.api().get_container_archive_info(container, Some(ContainerArchiveInfoOptions { path: path.to_owned() })).await)
    }

    pub async fn upload(&self, container: &str, uploads: &[Upload]) -> Result<(), DockerError> {
        self.upload_entries(container, uploads, |archive, Upload { path, mode, uid, gid, bytes, .. }| {
            let content = bytes.expose_secret();
            let mut header = Header::new_gnu();
            header.set_size(u64::try_from(content.len()).map_err(io::Error::other)?);
            header.set_mode(*mode);
            header.set_uid(u64::from(*uid));
            header.set_gid(u64::from(*gid));
            archive.append_data(&mut header, path.trim_matches('/'), content)
        })
        .await
    }

    pub async fn upload_file(&self, container: &str, path: &str, mut file: File) -> Result<(), DockerError> {
        file.rewind().await?;
        let bytes = file.metadata().await?.len();
        let mut header = Header::new_gnu();
        header.set_path(path.trim_matches('/'))?;
        header.set_size(bytes);
        header.set_mode(FILE_MODE);
        header.set_cksum();
        let header = *header.as_bytes();
        let block = u64::try_from(header.len()).map_err(io::Error::other)?;
        let ending = repeat(0).take(bytes.next_multiple_of(block) - bytes + 2 * block);
        self.upload_archive(container, "/", io::Cursor::new(header).chain(file.take(bytes)).chain(ending)).await
    }

    async fn upload_entries<T>(&self, container: &str, entries: &[T], append: impl Fn(&mut Builder<Vec<u8>>, &T) -> io::Result<()>) -> Result<(), DockerError> {
        match entries {
            [] => Ok(()),
            entries => {
                let mut archive = Builder::new(Vec::new());
                entries.iter().try_for_each(|entry| append(&mut archive, entry))?;
                self.upload_archive(container, "/", io::Cursor::new(archive.into_inner()?)).await
            }
        }
    }

    pub async fn upload_archive(&self, container: &str, root: &str, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<(), DockerError> {
        let options = UploadToContainerOptions { path: root.to_owned(), no_overwrite_dir_non_dir: Some("true".to_owned()), ..UploadToContainerOptions::default() };
        let body = body_try_stream(ReaderStream::with_capacity(archive, ARCHIVE_BUFFER));
        self.api().upload_to_container(container, Some(options), body).await.map_err(DockerError::operation("upload files to container", container))
    }

    pub async fn read_file(&self, namespace: &Namespace, container: &str, path: &str, limits: Limits) -> Result<Option<Vec<u8>>, DockerError> {
        let path = &format!("/{}", path.trim_matches('/'));
        let Some(file) = self.file_status(container, path).await? else { return Ok(None) };
        permissions(&file).ok_or_else(|| DockerError::NotRegularFile { container: container.to_owned(), path: path.clone() })?;
        match self.run_within(namespace, container, &["cat", "--"], &[path], limits).await {
            Err(stopped) if stopped.status() == Some(409) => self.read_archived(container, path, limits).await,
            Err(DockerError::Exited { .. }) if self.file_status(container, path).await?.is_none() => Ok(None),
            read => read.map(Some),
        }
    }

    async fn read_archived(&self, container: &str, path: &str, limits: Limits) -> Result<Option<Vec<u8>>, DockerError> {
        let limit = limits.bytes;
        let mut archive = Vec::new();
        let capacity = limit.saturating_add(ARCHIVE_BUFFER);
        let mut download = self.archive(container, path).take(u64::try_from(capacity).unwrap_or(u64::MAX));
        match within(limits.within, container, download.read_to_end(&mut archive)).await {
            Err(absent) if absent.status() == Some(404) => return Ok(None),
            downloaded => downloaded?,
        };
        match regular_file(&archive) {
            Ok(Some(content)) if content.len() <= limit => Ok(Some(content.to_vec())),
            Ok(None) => Err(DockerError::NotRegularFile { container: container.to_owned(), path: path.to_owned() }),
            Err(source) if archive.len() < capacity => Err(DockerError::malformed(format!("archive of `{path}` in container `{container}`"), source)),
            Ok(Some(_)) | Err(_) => Err(DockerError::OutputLimit { container: format!("{container}:{path}"), limit }),
        }
    }

    pub async fn download_archive(&self, container: &str, path: &str, output: &mut (impl AsyncWrite + Unpin)) -> Result<u64, DockerError> {
        Ok(copy_buf(&mut self.archive(container, path), output).await?)
    }

    pub(crate) async fn copy_files(&self, from: &str, to: &str, paths: impl Iterator<Item = &str>) -> Result<(), DockerError> {
        let reading = paths.map(async |path| {
            let mut file = Vec::new();
            match self.download_archive(from, path, &mut file).await {
                Err(absent) if absent.status() == Some(404) => Ok(None),
                downloaded => downloaded.map(|_| Some((path, file))),
            }
        });
        let files = future::join_all(reading).await.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
        self.upload_entries(to, &files, |archive, (path, file)| {
            Archive::new(file.as_slice()).entries()?.try_for_each(|entry| {
                let entry = entry?;
                archive.append_data(&mut entry.header().clone(), path.trim_matches('/'), entry)
            })
        })
        .await
    }

    fn archive(&self, container: &str, path: &str) -> impl AsyncBufRead + Unpin {
        StreamReader::new(self.api().download_from_container(container, Some(DownloadFromContainerOptions { path: path.to_owned() })).map_err(io::Error::other))
    }

    pub async fn replace_file(&self, namespace: &Namespace, container: &str, upload: Upload) -> Result<(), DockerError> {
        let destination = format!("/{}", upload.path.trim_matches('/'));
        let held = self.container(container).await?.ok_or_else(|| DockerError::missing(container))?;
        let id = id_of(&held)?;
        let mode = match self.file_status(id, &destination).await? {
            Some(file) => permissions(&file).ok_or_else(|| DockerError::NotRegularFile { container: id.to_owned(), path: destination.clone() })?,
            None => upload.mode,
        };
        if !is_active(&held) {
            return self.upload(id, &[Upload { path: destination, mode, ..upload }]).await;
        }
        let (folder, _) = destination.rsplit_once('/').unwrap_or_default();
        let staged = Upload { path: format!("{folder}/.{}.staged", Uuid::new_v4().simple()), mode, ..upload };
        let (docker, namespace, id) = (self.clone(), namespace.clone(), id.to_owned());
        let replacing = async move {
            let replaced = async {
                docker.upload(&id, slice::from_ref(&staged)).await?;
                docker.run_as_root(&namespace, &id, &["mv", "-fT", "--"], &[&staged.path, &destination]).await
            };
            match replaced.await {
                Ok(()) => Ok(()),
                failed => DockerError::cleaned(failed, docker.unfenced().run_as_root(&namespace, &id, &["rm", "-f", "--"], &[&staged.path]).await),
            }
        };
        self.finishing(Box::pin(replacing)).await
    }

    pub async fn restart_with(&self, container: &str, uploads: Vec<Upload>) -> Result<(), DockerError> {
        let (docker, id) = (self.clone(), container.to_owned());
        let restarting = async move {
            docker.stop(&id).await?;
            let uploaded = docker.upload(&id, &uploads).await;
            DockerError::cleaned(uploaded, docker.unfenced().launch(&id).await.map(drop))
        };
        self.finishing(Box::pin(restarting)).await
    }

    async fn run_as_root(&self, namespace: &Namespace, container: &str, command: &[&str], paths: &[&str]) -> Result<(), DockerError> {
        let ran = match self.run_within(namespace, container, command, paths, Limits { .. }).await {
            Err(stopped) if stopped.status() == Some(409) => {
                let host = HostConfig { volumes_from: Some(vec![container.to_owned()]), ..HostConfig::default() };
                self.run_beside(namespace, container, host, words(command, "", paths), Limits { .. }).await.map_err(|_| stopped)
            }
            ran => ran,
        };
        ran.map(drop)
    }

    async fn run_within(&self, namespace: &Namespace, container: &str, command: &[&str], paths: &[&str], limits: Limits) -> Result<Vec<u8>, DockerError> {
        let own = words(command, "", paths);
        let config = ExecConfig { user: Some("0".to_owned()), privileged: Some(true), cmd: Some(own), ..ExecConfig::default() };
        match self.capture(container, config, None, limits).await?.success(|| line(command.iter().chain(paths))).map_err(DockerError::exited(container)) {
            Err(DockerError::Exited { source: CommandError { status: ExitStatus::Exited(126 | 127), .. }, .. }) => {
                let host = HostConfig { pid_mode: Some(format!("container:{container}")), cap_add: Some(vec!["SYS_PTRACE".to_owned()]), ..HostConfig::default() };
                self.run_beside(namespace, container, host, words(command, "/proc/1/root", paths), limits).await
            }
            ran => ran,
        }
    }

    pub(super) async fn run_beside(&self, namespace: &Namespace, container: &str, host: HostConfig, command: Vec<String>, limits: Limits) -> Result<Vec<u8>, DockerError> {
        let invocation = line(&command);
        let started = temporary::Container::with_curl(self, namespace, host).await?;
        started.scoped(async |helper| helper.run(command, limits).await?.success(|| invocation).map_err(DockerError::exited(container))).await
    }
}

fn words(command: &[&str], root: &str, paths: &[&str]) -> Vec<String> { command.iter().map(|&word| word.to_owned()).chain(paths.iter().map(|path| format!("{root}{path}"))).collect() }

fn regular_file(bytes: &[u8]) -> io::Result<Option<&[u8]>> {
    let mut archive = Archive::new(bytes);
    let first = archive.entries()?.next().transpose()?;
    let Some(file) = first.filter(|entry| entry.header().entry_type().is_file()) else { return Ok(None) };
    let offset = usize::try_from(file.raw_file_position()).map_err(io::Error::other)?;
    let size = usize::try_from(file.size()).map_err(io::Error::other)?;
    let content = bytes.get(offset..).and_then(|body| body.get(..size)).ok_or(io::ErrorKind::UnexpectedEof)?;
    Ok(Some(content))
}

fn permissions(file: &PathStatResponse) -> Option<u32> {
    const GO_FILE_TYPE: u32 = 0x8F28_0000;
    let mode = file.file_mode;
    (mode & GO_FILE_TYPE == 0).then_some((mode & 0o777) | ((mode >> 12) & 0o6000) | ((mode >> 11) & 0o1000))
}
