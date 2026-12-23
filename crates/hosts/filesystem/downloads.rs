use std::borrow::Cow;
use std::fs::Permissions;
use std::io::{self, BufReader, ErrorKind, Seek};
use std::os::unix::fs::PermissionsExt;
use std::path::{self, Path, PathBuf};

use flate2::bufread::GzDecoder;
use hmac_sha256::Hash;
use reqwest::{Client, StatusCode};
use tar::Archive;
use tokio::io::{AsyncWrite, AsyncWriteExt, BufWriter};
use tokio::task;

use crate::{directories, replacement};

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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Download<'_> {
    pub async fn read(&self, client: &Client) -> Result<Vec<u8>, DownloadError> { self.write(client, Vec::new()).await }

    pub async fn install(&self, client: &Client, artifact: Artifact<'_>) -> Result<(), DownloadError> {
        let installed = match artifact {
            Artifact::Executable(file) => Cow::Borrowed(file),
            Artifact::Archive { root, executable } => Cow::Owned(root.join(executable)),
        };
        let receipt = installed.with_added_extension("sha256");
        let received = match fs_err::tokio::read(&receipt).await {
            Err(absent) if absent.kind() == ErrorKind::NotFound => Vec::new(),
            read => read?,
        };
        if received == self.sha256 && fs_err::tokio::try_exists(&installed).await? {
            return Ok(());
        }
        let sha256 = self.sha256;
        let placed = match artifact {
            Artifact::Executable(file) => {
                let file = file.to_owned();
                let staged = task::spawn_blocking(move || replacement::stage(&file, 0o755)).await.map_err(io::Error::from)??;
                let output = tokio::fs::File::from_std(staged.try_clone()?);
                drop(self.write(client, BufWriter::new(output)).await?);
                task::spawn_blocking(move || {
                    staged.set_permissions(Permissions::from_mode(0o755))?;
                    record(&receipt, sha256, || staged.commit())
                })
            }
            Artifact::Archive { root, executable } => {
                let scratch = tokio::fs::File::from_std(tempfile::tempfile()?);
                let mut archive = self.write(client, BufWriter::new(scratch)).await?.into_inner().into_std().await;
                let (root, executable, url) = (root.to_owned(), executable.to_owned(), self.url.to_owned());
                task::spawn_blocking(move || {
                    archive.rewind()?;
                    let root = path::absolute(root)?;
                    directories::create(&root)?;
                    let staged = tempfile::tempdir_in(&root)?;
                    Archive::new(GzDecoder::new(BufReader::new(archive))).unpack(staged.path())?;
                    let runs = match fs_err::metadata(staged.path().join(&executable)) {
                        Err(absent) if absent.kind() == ErrorKind::NotFound => false,
                        found => found.map(|found| found.is_file() && found.permissions().mode() & 0o111 != 0)?,
                    };
                    runs.ok_or(DownloadError::MissingExecutable { url, executable })?;
                    record(&receipt, sha256, || place(staged.path(), &root))
                })
            }
        };
        placed.await.map_err(io::Error::from)?
    }

    async fn write<W: AsyncWrite + Unpin>(&self, client: &Client, mut target: W) -> Result<W, DownloadError> {
        let Self { url, sha256 } = *self;
        let failed = |source| DownloadError::Request { url: url.to_owned(), source };
        let mut answer = client.get(url).send().await.map_err(failed)?;
        match answer.status() {
            StatusCode::OK => {
                let mut hash = Hash::new();
                while let Some(chunk) = answer.chunk().await.map_err(failed)? {
                    hash.update(&chunk);
                    target.write_all(&chunk).await?;
                }
                target.flush().await?;
                let found = hash.finalize();
                (found == sha256).then_some(target).ok_or_else(|| DownloadError::Digest { url: url.to_owned(), expected: sha256, found })
            }
            status => {
                let body = answer.bytes().await.unwrap_or_default();
                Err(DownloadError::Status { url: url.to_owned(), status, body: String::from_utf8_lossy(&body).into_owned() })
            }
        }
    }
}

fn place(source: &Path, destination: &Path) -> io::Result<()> {
    fs_err::create_dir_all(destination)?;
    for item in fs_err::read_dir(source)? {
        let item = item?;
        let (from, to, kind) = (item.path(), destination.join(item.file_name()), item.file_type()?);
        if kind.is_dir() {
            place(&from, &to)?;
        } else {
            kind.is_file().then(|| fs_err::File::open(&from)?.sync_all()).transpose()?;
            fs_err::rename(from, to)?;
        }
    }
    directories::sync(destination)
}

fn record(receipt: &Path, sha256: [u8; 32], place: impl FnOnce() -> io::Result<()>) -> Result<(), DownloadError> {
    match fs_err::remove_file(receipt) {
        Ok(()) => directories::sync(receipt.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new(".")))?,
        Err(absent) if absent.kind() == ErrorKind::NotFound => (),
        Err(source) => return Err(source.into()),
    }
    place()?;
    Ok(replacement::replace(receipt, 0o644, sha256.as_slice())?)
}
