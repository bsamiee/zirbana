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
use tokio::io::{AsyncWrite, AsyncWriteExt, BufWriter};
use walkdir::WalkDir;

use crate::locks::{Access, Lock};
use crate::replacement::{clear, commit, parent, swap, sync, temporary_file};
use crate::{blocking, digest, existing, replace};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Artifact<'path> {
    Executable(&'path Path),
    Archive { root: &'path Path, executable: &'path Path },
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DownloadError {
    #[error("could not download `{url}`")]
    Request { url: String, source: reqwest::Error },
    #[error("`{url}` answered {status}{}{body}", match body.as_str() { "" => "", _ => ": " })]
    Status { url: String, status: StatusCode, body: String },
    #[error("`{url}` has SHA-256 {}, expected {}", hex::encode(.found), hex::encode(.expected))]
    Digest { url: String, expected: [u8; 32], found: [u8; 32] },
    #[error("the archive at `{url}` has no executable `{}`", executable.display())]
    MissingExecutable { url: String, executable: PathBuf },
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl DownloadError {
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

    pub async fn install(&self, artifact: Artifact<'_>) -> Result<(), DownloadError> {
        let sha256 = self.sha256;
        match artifact {
            Artifact::Executable(file) => {
                let path = path::absolute(file)?;
                let stage = move || {
                    let metadata = existing(fs_err::symlink_metadata(&path))?;
                    let is_executable = metadata.is_some_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o7777 == 0o755);
                    let is_current = is_executable && digest(fs_err::File::open(&path)?)? == sha256;
                    (!is_current).then(|| temporary_file(&path).map(|staged| (staged, path))).transpose()
                };
                let Some((staged, destination)) = blocking(stage).await? else { return Ok(()) };
                self.fetch(staged.as_file()).await?;
                blocking(move || commit(staged, &destination, 0o755)).await.map_err(DownloadError::Io)
            }
            Artifact::Archive { root, executable } => {
                let root = path::absolute(root)?;
                root.file_name().ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "the archive needs its own directory"))?;
                let [lock, staged] = ["lock", "staged"].map(|name| root.with_added_extension(name));
                let release = Release { _lock: Lock::acquire_async(lock, Access::Exclusive).await?, staged, root, executable: executable.to_owned(), sha256 };
                let Some((archive, release)) = blocking(move || release.prepare()).await? else { return Ok(()) };
                self.fetch(&archive).await?;
                blocking(move || release.unpack(archive)).await?.ok_or_else(|| DownloadError::MissingExecutable { url: self.url.to_owned(), executable: executable.to_owned() })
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
        static CLIENT: OnceLock<Client> = OnceLock::new();
        let build = || {
            let builder = Client::builder().user_agent(concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")));
            let builder = builder.connect_timeout(Duration::from_secs(15)).read_timeout(Duration::from_secs(30));
            builder.no_gzip().no_brotli().no_zstd().no_deflate().build()
        };
        let client = CLIENT.get_or_try_init(build).map_err(|source| self.request_error(source))?;
        (|| self.attempt(client, &target)).retry(ExponentialBuilder::default().with_jitter()).when(DownloadError::is_transient).await
    }

    async fn attempt<W: AsyncWrite + Unpin>(&self, client: &Client, target: &impl Fn() -> io::Result<W>) -> Result<W, DownloadError> {
        let Self { url, sha256 } = *self;
        let mut response = client.get(url).send().await.map_err(|source| self.request_error(source))?;
        match response.status() {
            StatusCode::OK => {
                let (mut target, mut hash) = (target()?, Sha256::new());
                while let Some(chunk) = response.chunk().await.map_err(|source| self.request_error(source))? {
                    hash.update(&chunk);
                    target.write_all(&chunk).await?;
                }
                target.flush().await?;
                let found = hash.finalize().into();
                (found == sha256).then_some(target).ok_or_else(|| DownloadError::Digest { url: url.to_owned(), expected: sha256, found })
            }
            status => {
                let mut body = response.bytes().await.unwrap_or_default();
                body.truncate(4096);
                Err(DownloadError::Status { url: url.to_owned(), status, body: String::from_utf8_lossy(&body).into_owned() })
            }
        }
    }

    fn request_error(&self, source: reqwest::Error) -> DownloadError { DownloadError::Request { url: self.url.to_owned(), source } }
}

struct Release {
    _lock: Lock,
    staged: PathBuf,
    root: PathBuf,
    executable: PathBuf,
    sha256: [u8; 32],
}

impl Release {
    fn has_executable(&self, root: &Path) -> io::Result<bool> {
        existing(fs_err::canonicalize(root.join(&self.executable)))?.map_or(Ok(false), |path| {
            let metadata = fs_err::metadata(&path)?;
            Ok(path.starts_with(fs_err::canonicalize(root)?) && metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        })
    }

    fn prepare(self) -> io::Result<Option<(File, Self)>> {
        let receipt = |folder: &Path| existing(fs_err::read(folder.join(".sha256"))).map(|bytes| bytes.and_then(|bytes| <[u8; 32]>::try_from(bytes).ok()));
        let installed = match receipt(&self.root)? {
            None if receipt(&self.staged)?.is_some() => self.publish().and_then(|()| receipt(&self.root))?,
            installed => installed,
        };
        let is_current = installed == Some(self.sha256) && self.has_executable(&self.root)?;
        clear(&self.staged).or_else(|error| is_current.ok_or(error))?;
        (!is_current).then(|| tempfile::tempfile_in(parent(&self.root)).map(|archive| (archive, self))).transpose()
    }

    fn unpack(self, mut archive: File) -> io::Result<bool> {
        let unfinished = DropGuard::new(&self.staged, |staged| drop(clear(staged)));
        archive.rewind()?;
        Archive::new(MultiGzDecoder::new(BufReader::new(archive))).unpack(&self.staged)?;
        if !self.has_executable(&self.staged)? {
            return Ok(false);
        }
        WalkDir::new(&self.staged).contents_first(true).into_iter().try_for_each(|entry| match entry? {
            entry if entry.file_type().is_symlink() => Ok(()),
            entry => sync(entry.path()),
        })?;
        replace(&self.staged.join(".sha256"), 0o644, self.sha256.as_slice())?;
        DropGuard::dismiss(unfinished);
        self.publish().map(|()| true)
    }

    fn publish(&self) -> io::Result<()> {
        swap(&self.staged, &self.root, Some(&fs_err::metadata(&self.staged)?), || existing(fs_err::remove_file(self.root.join(".sha256"))))?;
        sync(parent(&self.root)).inspect(|()| drop(clear(&self.staged)))
    }
}
