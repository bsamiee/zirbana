use core::time::Duration;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Seek};
use std::os::unix::fs::PermissionsExt;
use std::path::{self, Path, PathBuf};
use std::sync::OnceLock;

use backon::{ExponentialBuilder, Retryable};
use flate2::bufread::MultiGzDecoder;
use hmac_sha256::Hash;
use reqwest::{Client, StatusCode};
use tar::Archive;
use tokio::io::{AsyncWrite, AsyncWriteExt};

use crate::locks::{Access, Lock};
use crate::replacement::Taken;
use crate::{blocking, directories, existing, replacement};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Download<'url> {
    pub url: &'url str,
    pub sha256: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Artifact<'path> {
    Executable(&'path Path),
    Archive { root: &'path Path, executable: &'path Path },
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("could not download `{url}`")]
    Request { url: String, source: reqwest::Error },
    #[error("`{url}` answered {status}{}", if body.is_empty() { String::new() } else { format!(": {body}") })]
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

#[derive(Clone)]
struct Release {
    root: PathBuf,
    executable: PathBuf,
    sha256: [u8; 32],
}

impl Release {
    fn staged(&self) -> PathBuf { self.root.with_added_extension("staged") }

    fn is_installed(&self) -> io::Result<bool> {
        let receipt = existing(fs_err::read(self.root.join(".sha256")))?;
        Ok(receipt.is_some_and(|held| held == self.sha256) && has_executable(&self.root, &self.executable)? && !fs_err::exists(self.staged())?)
    }

    fn place(&self, archive: impl Read) -> io::Result<bool> {
        let path = self.staged();
        let staged = tempfile::Builder::new().prefix(path.file_name().unwrap_or_default()).rand_bytes(0).tempdir_in(path.parent().unwrap_or(&path))?;
        Archive::new(MultiGzDecoder::new(BufReader::new(archive))).unpack(&staged)?;
        let complete = has_executable(staged.path(), &self.executable)?;
        if complete {
            replacement::replace(&staged.path().join(".sha256"), 0o644, self.sha256.as_slice())?;
            replacement::publish(staged, &self.root, Taken::Exchange)?;
        }
        Ok(complete)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Download<'_> {
    pub async fn read(&self) -> Result<Vec<u8>, DownloadError> { self.write(|| Ok(Vec::new())).await }

    pub async fn install(&self, artifact: Artifact<'_>) -> Result<(), DownloadError> {
        let sha256 = self.sha256;
        match artifact {
            Artifact::Executable(file) => {
                let file = path::absolute(file)?;
                let held = file.clone();
                if blocking(move || is_program(&held, sha256)).await? {
                    return Ok(());
                }
                let program = self.fetch(&file).await?;
                Ok(blocking(move || replacement::create(&file, 0o755, program)).await?)
            }
            Artifact::Archive { root, executable } => {
                let root = path::absolute(root)?;
                root.file_name().ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "the archive needs its own directory"))?;
                let release = Release { root, executable: executable.to_owned(), sha256 };
                let (found, recovered) = (release.clone(), release.clone());
                if blocking(move || found.is_installed()).await? {
                    return Ok(());
                }
                let waited = Lock::acquire_async(release.root.with_added_extension("lock"), Access::Exclusive).await?;
                let recovering = blocking(move || {
                    existing(fs_err::remove_dir_all(recovered.staged()))?;
                    recovered.is_installed().map(|installed| (waited, installed))
                });
                let (installing, installed) = recovering.await?;
                if installed {
                    return Ok(());
                }
                let archive = self.fetch(&release.root).await?;
                let placing = blocking(move || {
                    let _installing = installing;
                    release.place(archive)
                });
                placing.await?.ok_or_else(|| DownloadError::MissingExecutable { url: self.url.to_owned(), executable: executable.to_owned() })
            }
        }
    }

    async fn fetch(&self, destination: &Path) -> Result<fs_err::File, DownloadError> {
        let folder = destination.parent().unwrap_or(destination).to_owned();
        let created = folder.clone();
        blocking(move || directories::create(&created)).await?;
        let scratch = || tempfile::tempfile_in(&folder).map(|file| fs_err::tokio::File::from_std(fs_err::File::from_parts(file, destination)));
        let mut fetched = self.write(scratch).await?.into_std().await;
        fetched.rewind()?;
        Ok(fetched)
    }

    async fn write<W: AsyncWrite + Unpin>(&self, target: impl Fn() -> io::Result<W>) -> Result<W, DownloadError> {
        static CLIENT: OnceLock<Client> = OnceLock::new();
        let build = || {
            let named = Client::builder().user_agent(concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")));
            let limited = named.connect_timeout(Duration::from_secs(15)).read_timeout(Duration::from_secs(30));
            limited.no_gzip().no_brotli().no_zstd().no_deflate().build()
        };
        let client = CLIENT.get_or_try_init(build).map_err(|source| self.failed(source))?;
        (|| self.attempt(client, &target)).retry(ExponentialBuilder::default().with_jitter()).when(DownloadError::is_transient).await
    }

    async fn attempt<W: AsyncWrite + Unpin>(&self, client: &Client, target: &impl Fn() -> io::Result<W>) -> Result<W, DownloadError> {
        let Self { url, sha256 } = *self;
        let mut answer = client.get(url).send().await.map_err(|source| self.failed(source))?;
        match answer.status() {
            StatusCode::OK => {
                let (mut target, mut hash) = (target()?, Hash::new());
                while let Some(chunk) = answer.chunk().await.map_err(|source| self.failed(source))? {
                    hash.update(&chunk);
                    target.write_all(&chunk).await?;
                }
                target.flush().await?;
                let found = hash.finalize();
                (found == sha256).then_some(target).ok_or_else(|| DownloadError::Digest { url: url.to_owned(), expected: sha256, found })
            }
            status => {
                const SHOWN: usize = 4096;
                let mut body = Vec::new();
                while body.len() < SHOWN
                    && let Ok(Some(chunk)) = answer.chunk().await
                {
                    body.extend_from_slice(&chunk);
                }
                body.truncate(SHOWN);
                Err(DownloadError::Status { url: url.to_owned(), status, body: String::from_utf8_lossy(&body).into_owned() })
            }
        }
    }

    fn failed(&self, source: reqwest::Error) -> DownloadError { DownloadError::Request { url: self.url.to_owned(), source } }
}

pub fn digest(path: &Path) -> io::Result<Option<[u8; 32]>> {
    let Some(file) = existing(fs_err::File::open(path))? else { return Ok(None) };
    let mut file = BufReader::new(file);
    let mut digest = Hash::new();
    loop {
        let bytes = file.fill_buf()?;
        match bytes.len() {
            0 => return Ok(Some(digest.finalize())),
            length => {
                digest.update(bytes);
                file.consume(length);
            }
        }
    }
}

fn is_program(path: &Path, sha256: [u8; 32]) -> io::Result<bool> {
    let held = existing(fs_err::symlink_metadata(path))?;
    Ok(held.is_some_and(|held| held.is_file() && held.permissions().mode() & 0o7777 == 0o755) && digest(path)? == Some(sha256))
}

fn has_executable(root: &Path, executable: &Path) -> io::Result<bool> {
    let Some(path) = existing(fs_err::canonicalize(root.join(executable)))? else { return Ok(false) };
    let held = fs_err::metadata(&path)?;
    Ok(path.starts_with(fs_err::canonicalize(root)?) && held.is_file() && held.permissions().mode() & 0o111 != 0)
}
