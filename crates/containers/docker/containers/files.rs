use std::io;

use bollard::body_try_stream;
use bollard::container::PathStatResponse;
use bollard::models::{ExecConfig, HostConfig};
use bollard::query_parameters::{ContainerArchiveInfoOptions, DownloadFromContainerOptions, UploadToContainerOptions};
use futures::{TryStreamExt, future};
use secrecy::{ExposeSecret, SecretSlice};
use tar::{Archive, Builder, Header};
use tokio::fs::File;
use tokio::io::{AsyncBufRead, AsyncRead, AsyncReadExt, AsyncWrite, copy_buf, repeat};
use tokio_util::io::{ReaderStream, StreamReader};
use uuid::Uuid;
use zirbana_terminal::process::{CommandError, ExitStatus, line};

use crate::client::{Docker, within};
use crate::containers::exec::Limits;
use crate::containers::helpers::HelperContainer;
use crate::containers::{id_of, is_active};
use crate::errors::{DockerError, found};
use crate::projects::Namespace;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Upload {
    pub path: String,
    pub mode: u32 = 0o600,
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
        found(self.api().get_container_archive_info(container, Some(ContainerArchiveInfoOptions { path: path.to_owned() })).await)
    }

    pub async fn upload(&self, container: &str, uploads: &[Upload]) -> Result<(), DockerError> {
        if uploads.is_empty() {
            return Ok(());
        }
        let mut archive = Builder::new(Vec::new());
        for Upload { path, mode, uid, gid, bytes, .. } in uploads {
            let content = bytes.expose_secret();
            let mut header = Header::new_gnu();
            header.set_size(u64::try_from(content.len()).map_err(io::Error::other)?);
            header.set_mode(*mode);
            header.set_uid(u64::from(*uid));
            header.set_gid(u64::from(*gid));
            archive.append_data(&mut header, path.trim_matches('/'), content)?;
        }
        self.upload_archive(container, "/", io::Cursor::new(archive.into_inner()?)).await
    }

    pub async fn upload_file(&self, container: &str, path: &str, file: File) -> Result<(), DockerError> {
        const BLOCK: u64 = 512;
        let bytes = file.metadata().await?.len();
        let mut header = Header::new_gnu();
        header.set_path(path.trim_matches('/'))?;
        header.set_size(bytes);
        header.set_mode(0o600);
        header.set_cksum();
        let ending = repeat(0).take(bytes.next_multiple_of(BLOCK) - bytes + 2 * BLOCK);
        self.upload_archive(container, "/", io::Cursor::new(header.as_bytes().to_vec()).chain(file.take(bytes)).chain(ending)).await
    }

    pub async fn upload_archive(&self, container: &str, root: &str, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<(), DockerError> {
        let options = UploadToContainerOptions { path: root.to_owned(), no_overwrite_dir_non_dir: Some("true".to_owned()), ..UploadToContainerOptions::default() };
        let body = body_try_stream(ReaderStream::with_capacity(archive, 64 * 1024));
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
        let mut download = self.archive(container, path).take(u64::try_from(limit).unwrap_or(u64::MAX));
        match within(limits.within, container, download.read_to_end(&mut archive)).await {
            Err(absent) if absent.status() == Some(404) => return Ok(None),
            downloaded => downloaded?,
        };
        match regular_file(&archive) {
            Ok(Some(content)) => Ok(Some(content)),
            Ok(None) => Err(DockerError::NotRegularFile { container: container.to_owned(), path: path.to_owned() }),
            Err(_) if archive.len() == limit => Err(DockerError::OutputLimit { container: format!("{container}:{path}"), limit }),
            Err(source) => Err(DockerError::malformed(format!("archive of `{path}` in container `{container}`"), source)),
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
        if files.is_empty() {
            return Ok(());
        }
        let mut copied = Builder::new(Vec::new());
        for (path, file) in &files {
            for entry in Archive::new(file.as_slice()).entries()? {
                let entry = entry?;
                copied.append_data(&mut entry.header().clone(), path.trim_matches('/'), entry)?;
            }
        }
        self.upload_archive(to, "/", io::Cursor::new(copied.into_inner()?)).await
    }

    fn archive(&self, container: &str, path: &str) -> impl AsyncBufRead + Unpin {
        StreamReader::new(self.api().download_from_container(container, Some(DownloadFromContainerOptions { path: path.to_owned() })).map_err(io::Error::other))
    }

    pub async fn replace_file(&self, namespace: &Namespace, container: &str, upload: Upload) -> Result<(), DockerError> {
        let destination = format!("/{}", upload.path.trim_matches('/'));
        let (held, file) = future::join(self.container(container), self.file_status(container, &destination)).await;
        let held = held?.ok_or_else(|| DockerError::missing(container))?;
        let id = id_of(&held)?.to_owned();
        let mode = match file? {
            Some(file) => permissions(&file).ok_or_else(|| DockerError::NotRegularFile { container: id.clone(), path: destination.clone() })?,
            None => upload.mode,
        };
        if !is_active(&held) {
            return self.upload(&id, &[Upload { path: destination, mode, ..upload }]).await;
        }
        let (folder, _) = destination.rsplit_once('/').unwrap_or_default();
        let staged = format!("{folder}/.{}.staged", Uuid::new_v4().simple());
        let (docker, namespace, upload) = (self.clone(), namespace.clone(), Upload { path: staged.clone(), mode, ..upload });
        let replacing = async move {
            let replaced = async {
                docker.upload(&id, &[upload]).await?;
                docker.run_as_root(&namespace, &id, &["mv", "-fT", "--"], &[&staged, &destination]).await
            };
            match replaced.await {
                Ok(()) => Ok(()),
                failed => DockerError::cleaned(failed, docker.unfenced().run_as_root(&namespace, &id, &["rm", "-f", "--"], &[&staged]).await),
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
        let invocation = line(&own);
        let config = ExecConfig { user: Some("0".to_owned()), privileged: Some(true), cmd: Some(own), ..ExecConfig::default() };
        match self.capture(container, config, None, limits).await?.success(|| invocation).map_err(DockerError::exited(container)) {
            Err(DockerError::Exited { source: CommandError { status: ExitStatus::Exited(126 | 127), .. }, .. }) => {
                let host = HostConfig { pid_mode: Some(format!("container:{container}")), cap_add: Some(vec!["SYS_PTRACE".to_owned()]), ..HostConfig::default() };
                self.run_beside(namespace, container, host, words(command, "/proc/1/root", paths), limits).await
            }
            ran => ran,
        }
    }

    pub(super) async fn run_beside(&self, namespace: &Namespace, container: &str, host: HostConfig, command: Vec<String>, limits: Limits) -> Result<Vec<u8>, DockerError> {
        let invocation = line(&command);
        let started = HelperContainer::with_curl(self, namespace, host).await?;
        started.scoped(async |helper| helper.run(command, limits).await?.success(|| invocation).map_err(DockerError::exited(container))).await
    }
}

fn words(command: &[&str], root: &str, paths: &[&str]) -> Vec<String> { command.iter().map(|&word| word.to_owned()).chain(paths.iter().map(|path| format!("{root}{path}"))).collect() }

fn regular_file(archive: &[u8]) -> io::Result<Option<Vec<u8>>> {
    let mut archive = Archive::new(archive);
    let first = archive.entries()?.next().transpose()?;
    let Some(mut file) = first.filter(|entry| entry.header().entry_type().is_file()) else { return Ok(None) };
    let mut content = Vec::new();
    let copied = io::copy(&mut file, &mut content)?;
    (copied == file.size()).ok_or(io::ErrorKind::UnexpectedEof)?;
    Ok(Some(content))
}

fn permissions(file: &PathStatResponse) -> Option<u32> {
    const GO_FILE_TYPE: u32 = 0x8F28_0000;
    let mode = file.file_mode;
    (mode & GO_FILE_TYPE == 0).then_some((mode & 0o777) | ((mode >> 12) & 0o6000) | ((mode >> 11) & 0o1000))
}
