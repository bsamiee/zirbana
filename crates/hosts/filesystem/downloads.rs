use core::{mem::DropGuard, time::Duration};
use std::fs::File;
use std::io::{self, BufReader, ErrorKind, Seek};
use std::os::unix::fs::PermissionsExt;
use std::path::{self, Path, PathBuf};
use std::sync::OnceLock;

use backon::{ExponentialBuilder, Retryable};
use flate2::bufread::MultiGzDecoder;
use reqwest::{Client, StatusCode};
use sha2::{Digest, Sha256};
use tar::Archive;
use tempfile::NamedTempFile;
use tokio::io::{AsyncWrite, AsyncWriteExt, BufWriter};

use crate::locks::{Access, Lock, LockFile};
use crate::replacement::{Occupied, clear, commit, move_synced, parent, prepare_parent, sync, sync_folder};
use crate::{blocking, digest, existing, replace};

// --- [VALUES] --------------------------------------------------------------------------

const RECEIPT: &str = ".sha256";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Artifact {
    Executable(PathBuf),
    Archive { root: PathBuf, executable: PathBuf },
}

impl Artifact {
    fn is_current(&self, sha256: [u8; 32]) -> io::Result<bool> {
        match self {
            Self::Executable(file) => is_executable(file, sha256),
            Self::Archive { root, executable } => Release::is_complete(root, executable, sha256),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DownloadError {
    #[error("could not download `{url}`")]
    Request { url: String, source: reqwest::Error },
    #[error("`{url}` answered {status}{}{body}", match body.as_str() { "" => "", _ => ": " })]
    Status { url: String, status: StatusCode, body: String },
    #[error("`{url}` has SHA-256 {}, expected {}", hex::encode(.actual), hex::encode(.expected))]
    Digest { url: String, expected: [u8; 32], actual: [u8; 32] },
    #[error("the archive at `{url}` has no executable `{}`", executable.display())]
    MissingExecutable { url: String, executable: PathBuf },
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl DownloadError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Request { source, .. } if source.is_timeout() => ErrorKind::TimedOut,
            Self::Request { .. } => ErrorKind::Other,
            Self::Status { status, .. } => match *status {
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ErrorKind::PermissionDenied,
                StatusCode::NOT_FOUND | StatusCode::GONE => ErrorKind::NotFound,
                StatusCode::REQUEST_TIMEOUT => ErrorKind::TimedOut,
                StatusCode::CONFLICT | StatusCode::LOCKED | StatusCode::TOO_MANY_REQUESTS => ErrorKind::ResourceBusy,
                status if status.is_client_error() => ErrorKind::InvalidInput,
                _ => ErrorKind::Other,
            },
            Self::Digest { .. } | Self::MissingExecutable { .. } => ErrorKind::InvalidData,
            Self::Io(source) => source.kind(),
        }
    }

    fn is_transient(&self) -> bool {
        match self {
            Self::Request { source, .. } => !source.is_builder() && !source.is_redirect(),
            Self::Status { status, .. } => status.is_server_error() || matches!(*status, StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS),
            Self::Digest { .. } | Self::MissingExecutable { .. } | Self::Io(_) => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Download<'url> {
    pub url: &'url str,
    pub sha256: [u8; 32],
}

impl Download<'_> {
    pub async fn read(&self) -> Result<Vec<u8>, DownloadError> { self.write(|| Ok(Vec::new())).await }

    pub async fn is_installed(&self, artifact: Artifact) -> Result<bool, DownloadError> {
        let sha256 = self.sha256;
        Ok(blocking(move || artifact.is_current(sha256)).await?)
    }

    pub async fn install(&self, artifact: Artifact) -> Result<(), DownloadError> {
        let sha256 = self.sha256;
        match artifact {
            Artifact::Executable(file) => {
                let staging = move || {
                    let stage = || {
                        let path = prepare_parent(&file)?;
                        NamedTempFile::new_in(parent(&path)).map(|staged| (staged, path))
                    };
                    (!is_executable(&file, sha256)?).then(stage).transpose()
                };
                let Some((staged, path)) = blocking(staging).await? else { return Ok(()) };
                self.fetch(staged.as_file()).await?;
                Ok(blocking(move || commit(staged, &path, Some(0o755))).await?)
            }
            Artifact::Archive { root, executable } => {
                let release = Release::open(&root, executable, sha256).await?;
                let Some((archive, release)) = blocking(move || release.prepare()).await? else { return Ok(()) };
                self.fetch(&archive).await?;
                let url = self.url.to_owned();
                blocking(move || Ok(release.unpack(archive, url))).await?
            }
        }
    }

    async fn fetch(&self, file: &File) -> Result<(), DownloadError> {
        let truncate = || {
            let mut file = file.try_clone()?;
            file.set_len(0)?;
            file.rewind()?;
            Ok(BufWriter::with_capacity(1 << 20, tokio::fs::File::from_std(file)))
        };
        self.write(truncate).await.map(drop)
    }

    async fn write<W: AsyncWrite + Unpin>(&self, target: impl Fn() -> io::Result<W>) -> Result<W, DownloadError> {
        let (written, actual) = transfer(self.url, target).await?;
        (actual == self.sha256).then_some(written).ok_or_else(|| DownloadError::Digest { url: self.url.to_owned(), expected: self.sha256, actual })
    }
}

struct Release {
    root: PathBuf,
    staged: PathBuf,
    executable: PathBuf,
    sha256: [u8; 32],
    _lock: Lock,
}

impl Release {
    async fn open(root: &Path, executable: PathBuf, sha256: [u8; 32]) -> io::Result<Self> {
        let root = path::absolute(root)?;
        root.file_name().ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "the archive needs its own directory"))?;
        let [lock, staged] = ["lock", "staged"].map(|name| root.with_added_extension(name));
        Ok(Self { root, staged, executable, sha256, _lock: LockFile::new(lock).lock_async(Access::Exclusive).await? })
    }

    fn is_complete(folder: &Path, executable: &Path, sha256: [u8; 32]) -> io::Result<bool> {
        let receipt = folder.join(RECEIPT);
        Ok(existing(fs_err::symlink_metadata(folder))?.is_some_and(|metadata| metadata.is_dir())
            && existing(fs_err::symlink_metadata(&receipt))?.is_some_and(|metadata| metadata.is_file() && metadata.len() == sha256.len() as u64)
            && existing(fs_err::read(receipt))?.as_deref() == Some(sha256.as_slice())
            && contains_executable(folder, executable)?)
    }

    fn prepare(self) -> io::Result<Option<(File, Self)>> {
        let is_complete = |folder: &Path| Self::is_complete(folder, &self.executable, self.sha256);
        match is_complete(&self.root)? {
            true => {
                drop(self.discard());
                Ok(None)
            }
            false if is_complete(&self.staged)? => self.publish().map(|()| None),
            false => {
                self.discard()?;
                tempfile::tempfile_in(parent(&self.root)).map(|archive| Some((archive, self)))
            }
        }
    }

    fn unpack(&self, mut archive: File, url: String) -> Result<(), DownloadError> {
        let unfinished = DropGuard::new(self, |release| drop(release.discard()));
        archive.rewind()?;
        Archive::new(MultiGzDecoder::new(BufReader::new(archive))).unpack(&self.staged)?;
        contains_executable(&self.staged, &self.executable)?.ok_or_else(|| DownloadError::MissingExecutable { url, executable: self.executable.clone() })?;
        sync_folder(&self.staged)?;
        replace(&self.staged.join(RECEIPT), Some(0o644), self.sha256.as_slice())?;
        DropGuard::dismiss(unfinished);
        Ok(self.publish()?)
    }

    fn publish(&self) -> io::Result<()> { move_synced(&self.staged, &self.root, Occupied::Exchange).inspect(|()| drop(self.discard())) }

    fn discard(&self) -> io::Result<()> {
        clear(&self.staged.join(RECEIPT))?;
        existing(sync(&self.staged))?;
        clear(&self.staged)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_executable(file: &Path, sha256: [u8; 32]) -> io::Result<bool> {
    let is_program = existing(fs_err::symlink_metadata(file))?.is_some_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o7777 == 0o755);
    Ok(is_program && digest(fs_err::File::open(file)?)? == sha256)
}

fn contains_executable(root: &Path, executable: &Path) -> io::Result<bool> {
    existing(fs_err::canonicalize(root.join(executable)))?.map_or(Ok(false), |path| {
        let metadata = fs_err::metadata(&path)?;
        Ok(path.starts_with(fs_err::canonicalize(root)?) && metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    })
}

// --- [REQUESTS]

pub async fn fetch(url: &str) -> Result<Vec<u8>, DownloadError> { transfer(url, || Ok(Vec::new())).await.map(|(contents, _)| contents) }

async fn transfer<W: AsyncWrite + Unpin>(url: &str, target: impl Fn() -> io::Result<W>) -> Result<(W, [u8; 32]), DownloadError> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    let build = || {
        let builder = Client::builder().user_agent(concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")));
        let builder = builder.connect_timeout(Duration::from_secs(15)).read_timeout(Duration::from_secs(30));
        builder.no_gzip().no_brotli().no_zstd().no_deflate().build()
    };
    let client = CLIENT.get_or_try_init(build).map_err(|source| DownloadError::Request { url: url.to_owned(), source })?;
    (|| attempt(client, url, &target)).retry(ExponentialBuilder::default().with_jitter()).when(DownloadError::is_transient).await
}

async fn attempt<W: AsyncWrite + Unpin>(client: &Client, url: &str, target: &impl Fn() -> io::Result<W>) -> Result<(W, [u8; 32]), DownloadError> {
    let request_error = |source| DownloadError::Request { url: url.to_owned(), source };
    let mut response = client.get(url).send().await.map_err(request_error)?;
    match response.status() {
        StatusCode::OK => {
            let (mut target, mut hash) = (target()?, Sha256::new());
            let mut next = response.chunk().await;
            while let Ok(Some(chunk)) = next {
                hash.update(&chunk);
                target.write_all(&chunk).await?;
                next = response.chunk().await;
            }
            target.flush().await?;
            next.map(drop).map_err(request_error)?;
            Ok((target, hash.finalize().into()))
        }
        status => {
            const LIMIT: usize = 4096;
            let mut body = Vec::new();
            while body.len() < LIMIT
                && let Ok(Some(chunk)) = response.chunk().await
            {
                body.extend_from_slice(chunk.get(..LIMIT - body.len()).unwrap_or(&chunk));
            }
            Err(DownloadError::Status { url: url.to_owned(), status, body: String::from_utf8_lossy(&body).into_owned() })
        }
    }
}
