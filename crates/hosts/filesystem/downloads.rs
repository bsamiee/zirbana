use core::{mem::DropGuard, time::Duration};
use std::fs::File;
use std::io::{self, BufReader, ErrorKind, Seek};
use std::os::unix::fs::PermissionsExt;
use std::path::{self, Path, PathBuf};
use std::sync::OnceLock;

use backon::{ExponentialBuilder, Retryable};
use flate2::bufread::MultiGzDecoder;
use reqwest::{Client, StatusCode};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use sha2::{Digest, Sha256};
use tar::Archive;
use tokio::io::{AsyncWrite, AsyncWriteExt, BufWriter};
use walkdir::WalkDir;

use crate::locks::{Access, Lock};
use crate::replacement::{clear, commit, parent, sync, temporary_file};
use crate::{blocking, digest, existing, replace};

// --- [VALUES] --------------------------------------------------------------------------

const RECEIPT: &str = ".sha256";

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

    pub async fn is_installed(&self, artifact: Artifact<'_>) -> Result<bool, DownloadError> {
        let sha256 = self.sha256;
        Ok(match artifact {
            Artifact::Executable(file) => {
                let file = file.to_owned();
                blocking(move || executable_is_current(&file, sha256)).await?
            }
            Artifact::Archive { root, executable } => {
                let (root, executable) = (root.to_owned(), executable.to_owned());
                blocking(move || archive_is_current(&root, &executable, sha256)).await?
            }
        })
    }

    pub async fn install(&self, artifact: Artifact<'_>) -> Result<(), DownloadError> {
        let sha256 = self.sha256;
        match artifact {
            Artifact::Executable(file) => {
                let path = path::absolute(file)?;
                let stage = move || (!executable_is_current(&path, sha256)?).then(|| temporary_file(&path).map(|staged| (staged, path))).transpose();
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
                let mut next = response.chunk().await;
                while let Ok(Some(chunk)) = next {
                    hash.update(&chunk);
                    target.write_all(&chunk).await?;
                    next = response.chunk().await;
                }
                target.flush().await?;
                next.map(drop).map_err(|source| self.request_error(source))?;
                let found = hash.finalize().into();
                (found == sha256).then_some(target).ok_or_else(|| DownloadError::Digest { url: url.to_owned(), expected: sha256, found })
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
    fn prepare(self) -> io::Result<Option<(File, Self)>> {
        match archive_is_current(&self.root, &self.executable, self.sha256)? {
            true => {
                drop(self.discard());
                Ok(None)
            }
            false if archive_is_current(&self.staged, &self.executable, self.sha256)? => self.publish().map(|()| None),
            false => {
                self.discard()?;
                tempfile::tempfile_in(parent(&self.root)).map(|archive| Some((archive, self)))
            }
        }
    }

    fn unpack(self, mut archive: File) -> io::Result<bool> {
        let unfinished = DropGuard::new(&self, |release| drop(release.discard()));
        archive.rewind()?;
        Archive::new(MultiGzDecoder::new(BufReader::new(archive))).unpack(&self.staged)?;
        if !contains_executable(&self.staged, &self.executable)? {
            return Ok(false);
        }
        WalkDir::new(&self.staged).contents_first(true).into_iter().try_for_each(|entry| match entry? {
            entry if entry.file_type().is_symlink() => Ok(()),
            entry => sync(entry.path()),
        })?;
        replace(&self.staged.join(RECEIPT), 0o644, self.sha256.as_slice())?;
        DropGuard::dismiss(unfinished);
        self.publish().map(|()| true)
    }

    fn publish(&self) -> io::Result<()> {
        match existing(fs_err::symlink_metadata(&self.root))? {
            Some(_) => renameat_with(CWD, &self.staged, CWD, &self.root, RenameFlags::EXCHANGE).map_err(io::Error::from),
            None => fs_err::rename(&self.staged, &self.root),
        }?;
        sync(parent(&self.root)).inspect(|()| drop(self.discard()))
    }

    fn discard(&self) -> io::Result<()> {
        if existing(fs_err::symlink_metadata(&self.staged))?.is_some_and(|metadata| metadata.is_dir()) {
            clear(&self.staged.join(RECEIPT))?;
            sync(&self.staged)?;
        }
        clear(&self.staged)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn executable_is_current(file: &Path, sha256: [u8; 32]) -> io::Result<bool> {
    let executable = existing(fs_err::symlink_metadata(file))?.is_some_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o7777 == 0o755);
    Ok(executable && digest(fs_err::File::open(file)?)? == sha256)
}

fn archive_is_current(root: &Path, executable: &Path, sha256: [u8; 32]) -> io::Result<bool> {
    let receipt = root.join(RECEIPT);
    Ok(existing(fs_err::symlink_metadata(root))?.is_some_and(|metadata| metadata.is_dir())
        && existing(fs_err::symlink_metadata(&receipt))?.is_some_and(|metadata| metadata.is_file() && metadata.len() == sha256.len() as u64)
        && existing(fs_err::read(receipt))?.as_deref() == Some(sha256.as_slice())
        && contains_executable(root, executable)?)
}

fn contains_executable(root: &Path, executable: &Path) -> io::Result<bool> {
    existing(fs_err::canonicalize(root.join(executable)))?.map_or(Ok(false), |path| {
        let metadata = fs_err::metadata(&path)?;
        Ok(path.starts_with(fs_err::canonicalize(root)?) && metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    })
}
