use core::time::Duration;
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
use crate::replacement::{Staged, clear, parent};
use crate::{blocking, digest, directories, existing, replacement};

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

struct Release {
    root: PathBuf,
    executable: PathBuf,
    sha256: [u8; 32],
}

impl Release {
    fn is_installed(&self) -> io::Result<bool> {
        let receipt = existing(fs_err::read(self.root.join(".sha256")))?;
        Ok(receipt.is_some_and(|held| held == self.sha256) && has_executable(&self.root, &self.executable)?)
    }

    fn place(self, mut archive: std::fs::File) -> io::Result<bool> {
        let staged = Staged { beside: self.root.with_added_extension("staged"), path: self.root };
        clear(&staged.beside)?;
        archive.rewind()?;
        Archive::new(MultiGzDecoder::new(BufReader::new(archive))).unpack(&staged.beside)?;
        if !has_executable(&staged.beside, &self.executable)? {
            return Ok(false);
        }
        fs_err::write(staged.beside.join(".sha256"), self.sha256)?;
        WalkDir::new(&staged.beside).contents_first(true).into_iter().try_for_each(|entry| match entry? {
            held if held.file_type().is_symlink() => Ok(()),
            held => directories::sync(held.path()),
        })?;
        staged.commit(Some(&fs_err::metadata(&staged.beside)?))?;
        directories::sync(parent(&staged.path)).map(|()| true)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Download<'_> {
    pub async fn read(&self) -> Result<Vec<u8>, DownloadError> { self.write(|| Ok(Vec::new())).await }

    pub async fn install(&self, artifact: Artifact<'_>) -> Result<(), DownloadError> {
        let sha256 = self.sha256;
        match artifact {
            Artifact::Executable(file) => {
                let program = path::absolute(file)?;
                let staging = blocking(move || Ok((!is_program(&program, sha256)?).then(|| replacement::beside(&program)).transpose()?.map(|staged| (staged, program))));
                let Some((staged, path)) = staging.await? else { return Ok(()) };
                self.fetch(staged.as_file()).await?;
                Ok(blocking(move || replacement::commit(staged, &path, 0o755)).await?)
            }
            Artifact::Archive { root, executable } => {
                let root = path::absolute(root)?;
                root.file_name().ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "the archive needs its own directory"))?;
                let lock = Lock::acquire_async(root.with_added_extension("lock"), Access::Exclusive).await?;
                let wanted = Release { root, executable: executable.to_owned(), sha256 };
                let looking = blocking(move || Ok((!wanted.is_installed()?).then(|| tempfile::tempfile_in(parent(&wanted.root))).transpose()?.map(|archive| (archive, wanted))));
                let Some((archive, release)) = looking.await? else { return Ok(()) };
                self.fetch(&archive).await?;
                let placing = blocking(move || {
                    let _installing = lock;
                    release.place(archive)
                });
                placing.await?.ok_or_else(|| DownloadError::MissingExecutable { url: self.url.to_owned(), executable: executable.to_owned() })
            }
        }
    }

    async fn fetch(&self, file: &std::fs::File) -> Result<(), DownloadError> {
        let emptied = || {
            let mut file = file.try_clone()?;
            file.set_len(0)?;
            file.rewind()?;
            Ok(BufWriter::with_capacity(1 << 20, tokio::fs::File::from_std(file)))
        };
        self.write(emptied).await.map(drop)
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
                let (mut target, mut hash) = (target()?, Sha256::new());
                while let Some(chunk) = answer.chunk().await.map_err(|source| self.failed(source))? {
                    hash.update(&chunk);
                    target.write_all(&chunk).await?;
                }
                target.flush().await?;
                let found = hash.finalize().into();
                (found == sha256).then_some(target).ok_or_else(|| DownloadError::Digest { url: url.to_owned(), expected: sha256, found })
            }
            status => {
                let body = answer.bytes().await.unwrap_or_default();
                Err(DownloadError::Status { url: url.to_owned(), status, body: String::from_utf8_lossy(&body.slice(..body.len().min(4096))).into_owned() })
            }
        }
    }

    fn failed(&self, source: reqwest::Error) -> DownloadError { DownloadError::Request { url: self.url.to_owned(), source } }
}

fn is_program(path: &Path, sha256: [u8; 32]) -> io::Result<bool> {
    let held = existing(fs_err::symlink_metadata(path))?;
    Ok(held.is_some_and(|held| held.is_file() && held.permissions().mode() & 0o7777 == 0o755) && digest(fs_err::File::open(path)?)? == sha256)
}

fn has_executable(root: &Path, executable: &Path) -> io::Result<bool> {
    let Some(path) = existing(fs_err::canonicalize(root.join(executable)))? else { return Ok(false) };
    let held = fs_err::metadata(&path)?;
    Ok(path.starts_with(fs_err::canonicalize(root)?) && held.is_file() && held.permissions().mode() & 0o111 != 0)
}
