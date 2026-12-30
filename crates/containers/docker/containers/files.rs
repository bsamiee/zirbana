use std::collections::BTreeSet;
use std::io::{self, ErrorKind, Read};
use std::path::Path;

use bollard::models::{ExecConfig, HostConfig};
use bollard::query_parameters::{ContainerArchiveInfoOptions, DownloadFromContainerOptions, UploadToContainerOptions};
use bollard::{body_try_stream, container::PathStatResponse, errors::Error};
use futures::{FutureExt, StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretSlice};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_with::{As, base64::Base64};
use tar::{Archive, Builder, Header};
use tokio::fs::File;
use tokio::io::{AsyncBufRead, AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, copy_buf, repeat};
use tokio_util::io::{ReaderStream, StreamReader};
use zirbana_terminal::process::{CommandError, ExitStatus, line};

use super::{exec::Limits, temporary};
use crate::client::{Docker, within};
use crate::errors::{DockerError, allow_missing};
use crate::ownership::Namespace;

// --- [MODULES] -------------------------------------------------------------------------

mod exchange;

// --- [VALUES] --------------------------------------------------------------------------

const ARCHIVE_BUFFER: usize = 64 * 1024;
const FILE_MODE: u32 = 0o600;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(remote = "Self")]
pub struct Upload {
    pub path: String,
    pub mode: u32 = FILE_MODE,
    pub owner: FileOwner = FileOwner::Container,
    #[serde(serialize_with = "expose", deserialize_with = "As::<Base64>::deserialize")]
    pub bytes: SecretSlice<u8>,
    pub on_change: UploadChange = UploadChange::Recreate,
    pub exclusive: bool = false,
}

impl PartialEq for Upload {
    fn eq(&self, other: &Self) -> bool {
        let Self { path, mode, owner, bytes, on_change, exclusive } = self;
        (path, mode, owner, bytes.expose_secret(), on_change, exclusive) == (&other.path, &other.mode, &other.owner, other.bytes.expose_secret(), &other.on_change, &other.exclusive)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, derive_more::Display)]
pub enum FileOwner {
    #[display("the user of the container")]
    Container,
    #[display("{_0}:{_1}")]
    Ids(u32, u32),
    #[display("{user}{}", group.iter().format_with("", |group, write| write(&format_args!(":{group}"))))]
    Named { user: String, group: Option<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub enum UploadChange {
    Recreate,
    Reload,
    Replace,
    Keep,
}

impl UploadChange {
    const fn is_in_place(self) -> bool {
        match self {
            Self::Reload | Self::Replace => true,
            Self::Recreate | Self::Keep => false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileUpdate {
    pub uploads: Vec<Upload> = Vec::new(),
    pub removed: BTreeSet<String> = BTreeSet::new(),
    pub replaces_folders: bool = false,
}

impl FileUpdate {
    fn reloads(&self) -> bool { self.uploads.iter().any(|upload| upload.on_change == UploadChange::Reload) }

    fn nests(&self) -> bool {
        let lies_within = |inner: &str, outer: &str| inner != outer && Path::new(inner).starts_with(outer);
        self.removed.iter().any(|removed| self.uploads.iter().any(|upload| lies_within(&upload.path, removed) || lies_within(removed, &upload.path)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENCODING]

pub(super) fn serialize<S: Serializer>(uploads: &[Upload], serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Exposed<'upload>(#[serde(serialize_with = "Upload::serialize")] &'upload Upload);
    serializer.collect_seq(uploads.iter().map(Exposed))
}

pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Upload>, D::Error> {
    #[derive(Deserialize)]
    struct Stored(#[serde(deserialize_with = "Upload::deserialize")] Upload);
    Vec::<Stored>::deserialize(deserializer).map(|uploads| uploads.into_iter().map(|Stored(upload)| upload).collect())
}

fn expose<S: Serializer>(bytes: &SecretSlice<u8>, serializer: S) -> Result<S::Ok, S::Error> { As::<Base64>::serialize(&bytes.expose_secret(), serializer) }

// --- [WRITING]

impl Docker {
    pub async fn upload(&self, container: &str, uploads: &[Upload]) -> Result<(), DockerError> {
        let archives = self.archives(container, uploads.iter().map(|upload| (upload.path.clone(), upload))).await?;
        self.extract_each(container, archives).await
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

    pub(crate) async fn copy_files(&self, from: &str, to: &str, folders: &[&str], paths: &[&str]) -> Result<(), DockerError> {
        for folder in folders {
            let mut start = Vec::new();
            self.archive(from, folder).take(ARCHIVE_BUFFER as u64).read_to_end(&mut start).await?;
            self.upload_archive(to, "/", io::Cursor::new(folder_alone(folder, &start)?)).await?;
        }
        for path in paths {
            self.upload_archive(to, &format!("{}/", path.rsplit_once('/').unwrap_or_default().0), self.archive(from, path)).await?;
        }
        Ok(())
    }

    // --- [ARCHIVES]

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
        self.upload_archive(container, "/", AsyncReadExt::chain(io::Cursor::new(header), file.take(bytes)).chain(ending)).await
    }

    pub async fn upload_archive(&self, container: &str, root: &str, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<(), DockerError> {
        self.extract(container, UploadToContainerOptions { path: root.to_owned(), ..UploadToContainerOptions::default() }, archive).await
    }

    async fn archives<'upload>(&self, container: &str, uploads: impl IntoIterator<Item = (String, &'upload Upload)>) -> Result<Vec<(UploadToContainerOptions, Vec<u8>)>, DockerError> {
        let owned = uploads.into_iter().map(|(path, upload)| (&upload.owner, (path, upload))).into_group_map();
        let now = Timestamp::now();
        let modified = format!("{}.{:09}", now.as_second(), now.subsec_nanosecond());
        let packing = owned.into_iter().map(async |(owner, files)| {
            let ids = self.owner_ids(container, owner).boxed().await?;
            let (uid, gid) = ids.unwrap_or_default();
            let mut archive = Builder::new(Vec::new());
            files.into_iter().try_for_each(|(path, Upload { mode, bytes, .. })| {
                let content = bytes.expose_secret();
                let mut header = Header::new_gnu();
                header.set_size(u64::try_from(content.len()).map_err(io::Error::other)?);
                header.set_mode(*mode);
                header.set_uid(uid.into());
                header.set_gid(gid.into());
                archive.append_pax_extensions([("mtime", modified.as_bytes())])?;
                archive.append_data(&mut header, path.trim_matches('/'), content)
            })?;
            let options = UploadToContainerOptions { path: "/".to_owned(), copy_uidgid: ids.is_none().then(|| "true".to_owned()), ..UploadToContainerOptions::default() };
            Ok::<_, DockerError>((options, archive.into_inner()?))
        });
        future::join_all(packing).await.into_iter().collect()
    }

    async fn owner_ids(&self, container: &str, owner: &FileOwner) -> Result<Option<(u32, u32)>, DockerError> {
        let (user, group) = match owner {
            FileOwner::Container => return Ok(None),
            FileOwner::Ids(uid, gid) => return Ok(Some((*uid, *gid))),
            FileOwner::Named { user, group } => (user.as_str(), group.as_deref()),
        };
        let number = |text: &str| text.parse::<u32>().ok();
        if let Some(ids) = number(user).zip(group.and_then(number)) {
            return Ok(Some(ids));
        }
        let table = async |path: &str| {
            let linked = self.file_status(container, path).await?.map(|file| file.link_target).filter(|target| !target.is_empty());
            let table = self.read_archived(container, linked.as_deref().unwrap_or(path), Limits { .. }).await?;
            Ok::<_, DockerError>(String::from_utf8_lossy_owned(table.unwrap_or_default()))
        };
        let (users, groups) = future::join(table("/etc/passwd"), future::OptionFuture::from(group.map(|_| table("/etc/group")))).await;
        let (users, groups) = (users?, groups.transpose()?.unwrap_or_default());
        let known = |name: &str, id: &str| number(id).ok_or_else(|| DockerError::UnknownAccount { container: container.to_owned(), name: name.to_owned() });
        let (uid, primary) = account(&users, user).unwrap_or((user, "0"));
        let gid = group.map_or(primary, |name| account(&groups, name).map_or(name, |(id, _)| id));
        Ok(Some((known(user, uid)?, known(group.unwrap_or(user), gid)?)))
    }

    async fn extract_each(&self, container: &str, archives: Vec<(UploadToContainerOptions, Vec<u8>)>) -> Result<(), DockerError> {
        stream::iter(archives).map(Ok).try_for_each(async |(options, archive)| self.extract(container, options, io::Cursor::new(archive)).await).await
    }

    pub(super) async fn extract(&self, container: &str, options: UploadToContainerOptions, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<(), DockerError> {
        let options = UploadToContainerOptions { no_overwrite_dir_non_dir: Some("true".to_owned()), ..options };
        let body = body_try_stream(ReaderStream::with_capacity(archive, ARCHIVE_BUFFER));
        self.api().upload_to_container(container, Some(options), body).await.map_err(DockerError::operation("upload files to container", container))
    }
}

fn account<'table>(table: &'table str, key: &str) -> Option<(&'table str, &'table str)> {
    let rows = || table.lines().filter_map(|line| line.split(':').take(4).collect_array::<4>());
    let row = rows().find(|[name, ..]| *name == key).or_else(|| rows().find(|[_, _, id, _]| *id == key));
    row.map(|[_, _, id, group]| (id, group))
}

// --- [READING]

impl Docker {
    pub async fn file_status(&self, container: &str, path: &str) -> Result<Option<PathStatResponse>, DockerError> {
        allow_missing(self.api().get_container_archive_info(container, Some(ContainerArchiveInfoOptions { path: path.to_owned() })).await)
    }

    pub async fn read_file(&self, namespace: &Namespace, container: &str, path: &str, limits: Limits) -> Result<Option<Vec<u8>>, DockerError> {
        let path = &absolute(path);
        let Some(file) = self.file_status(container, path).await? else { return Ok(None) };
        permissions(&file).ok_or_else(|| DockerError::NotRegularFile { container: container.to_owned(), path: path.clone() })?;
        match self.run_within(namespace, container, &["cat", "--"], &[path], limits).await {
            Err(stopped) if stopped.status() == Some(409) => self.read_archived(container, path, limits).await,
            Err(DockerError::Exited { source: CommandError { status: ExitStatus::Exited(128..), .. }, .. }) => self.read_archived(container, path, limits).await,
            Err(DockerError::Exited { .. }) if self.file_status(container, path).await?.is_none() => Ok(None),
            read => read.map(Some),
        }
    }

    pub(crate) async fn read_archived(&self, container: &str, path: &str, limits: Limits) -> Result<Option<Vec<u8>>, DockerError> {
        Ok(self.read_upload(container, path, limits).await?.map(|file| file.bytes.expose_secret().to_vec()))
    }

    async fn read_upload(&self, container: &str, path: &str, limits: Limits) -> Result<Option<Upload>, DockerError> {
        let limit = limits.bytes;
        let mut archive = Vec::new();
        let capacity = limit.saturating_add(ARCHIVE_BUFFER);
        let mut download = self.archive(container, path).take(u64::try_from(capacity).unwrap_or(u64::MAX));
        match within(limits.within, container, download.read_to_end(&mut archive)).await {
            Err(absent) if absent.status() == Some(404) => return Ok(None),
            Err(DockerError::Engine(Error::DockerResponseServerError { status_code: 500, message })) if message.starts_with("RWLayer of container ") => {
                return self.wait_removed(container).await.map(|()| None);
            }
            downloaded => downloaded?,
        };
        match regular_file(path, &archive) {
            Ok(Some(file)) if file.bytes.expose_secret().len() <= limit => Ok(Some(file)),
            Ok(None) => Err(DockerError::NotRegularFile { container: container.to_owned(), path: path.to_owned() }),
            Err(source) if archive.len() < capacity => Err(DockerError::malformed(format!("archive of `{path}` in container `{container}`"), source)),
            Ok(Some(_)) | Err(_) => Err(DockerError::OutputLimit { container: format!("{container}:{path}"), limit }),
        }
    }

    pub async fn download_archive(&self, container: &str, path: &str, output: &mut (impl AsyncWrite + Unpin)) -> Result<u64, DockerError> {
        Ok(copy_buf(&mut self.archive(container, path), output).await?)
    }

    fn archive(&self, container: &str, path: &str) -> impl AsyncBufRead + Unpin + Send + use<> {
        StreamReader::new(self.api().download_from_container(container, Some(DownloadFromContainerOptions { path: path.to_owned() })).map_err(io::Error::other))
    }
}

// --- [COMMANDS]

impl Docker {
    async fn run_within(&self, namespace: &Namespace, container: &str, command: &[&str], paths: &[impl AsRef<str>], limits: Limits) -> Result<Vec<u8>, DockerError> {
        let own = words(command, "", paths);
        let config = ExecConfig { user: Some("0".to_owned()), privileged: Some(true), cmd: Some(own.clone()), ..ExecConfig::default() };
        match self.capture(container, config, None, limits).await?.success(|| line(&own)).map_err(DockerError::exited(container)) {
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

fn words(command: &[&str], root: &str, paths: &[impl AsRef<str>]) -> Vec<String> {
    command.iter().map(|&word| word.to_owned()).chain(paths.iter().map(|path| format!("{root}{}", path.as_ref()))).collect()
}

fn regular_file(path: &str, archive: &[u8]) -> io::Result<Option<Upload>> {
    let mut archive = Archive::new(archive);
    let first = archive.entries()?.next().transpose()?;
    let Some(mut file) = first.filter(|entry| entry.header().entry_type().is_file()) else { return Ok(None) };
    let (header, mut bytes) = (file.header().clone(), Vec::new());
    file.read_to_end(&mut bytes)?;
    let is_whole = u64::try_from(bytes.len()) == Ok(file.size());
    is_whole.ok_or(ErrorKind::UnexpectedEof)?;
    let id = |id: u64| u32::try_from(id).map_err(io::Error::other);
    Ok(Some(Upload { path: path.to_owned(), mode: header.mode()?, owner: FileOwner::Ids(id(header.uid()?)?, id(header.gid()?)?), bytes: bytes.into(), .. }))
}

fn folder_alone(path: &str, archive: &[u8]) -> io::Result<Vec<u8>> {
    let mut source = Archive::new(archive);
    let folder = source.entries()?.next().ok_or(ErrorKind::UnexpectedEof)??;
    let mut copy = Builder::new(Vec::new());
    copy.append_data(&mut folder.header().clone(), path.trim_matches('/'), io::empty())?;
    copy.into_inner()
}

fn permissions(file: &PathStatResponse) -> Option<u32> {
    const GO_FILE_TYPE: u32 = 0x8F28_0000;
    let mode = file.file_mode;
    (mode & GO_FILE_TYPE == 0).then_some((mode & 0o777) | ((mode >> 12) & 0o6000) | ((mode >> 11) & 0o1000))
}

fn absolute(path: &str) -> String { format!("/{}", path.trim_matches('/')) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use self::exchange::EditError;
pub use self::exchange::{Contents, Edit};
