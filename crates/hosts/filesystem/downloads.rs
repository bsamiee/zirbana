use std::fs::Permissions;
use std::io::{self, BufRead, BufReader, ErrorKind, Seek};
use std::os::unix::fs::PermissionsExt;
use std::path::{self, Component, Path, PathBuf};

use flate2::bufread::GzDecoder;
use hmac_sha256::Hash;
use reqwest::{Client, StatusCode};
use rustix::fs::{CWD, RenameFlags, renameat_with};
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
        match artifact {
            Artifact::Executable(file) => {
                let file = file.to_owned();
                let digest = self.sha256;
                let staged =
                    task::spawn_blocking(move || if executable_digest(&file)? == Some(digest) { Ok(None) } else { replacement::stage(&file, 0o755).map(Some) }).await.map_err(io::Error::from)??;
                let Some(staged) = staged else { return Ok(()) };
                let output = tokio::fs::File::from_std(staged.try_clone()?);
                drop(self.write(client, BufWriter::new(output)).await?);
                Ok(task::spawn_blocking(move || {
                    staged.set_permissions(Permissions::from_mode(0o755))?;
                    staged.commit()
                })
                .await
                .map_err(io::Error::from)??)
            }
            Artifact::Archive { root, executable } => {
                let missing = || DownloadError::MissingExecutable { url: self.url.to_owned(), executable: executable.to_owned() };
                let relative = executable.file_name().is_some() && executable.components().all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
                relative.ok_or_else(missing)?;
                let receipt = root.join(".sha256");
                let installed = match fs_err::tokio::read(&receipt).await {
                    Err(absent) if absent.kind() == ErrorKind::NotFound => false,
                    bytes => bytes? == self.sha256,
                };
                if installed {
                    let (folder, program) = (root.to_owned(), executable.to_owned());
                    if task::spawn_blocking(move || executable_in(&folder, &program)).await.map_err(io::Error::from)?? {
                        return Ok(());
                    }
                }
                let scratch = tokio::fs::File::from_std(tempfile::tempfile()?);
                let archive = self.write(client, BufWriter::new(scratch)).await?.into_inner().into_std().await;
                let (root, executable, digest, error) = (root.to_owned(), executable.to_owned(), self.sha256, missing());
                task::spawn_blocking(move || unpack(&root, &executable, digest, archive, error)).await.map_err(io::Error::from)?
            }
        }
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

pub fn executable_digest(path: &Path) -> io::Result<Option<[u8; 32]>> {
    let metadata = match fs_err::symlink_metadata(path) {
        Err(absent) if absent.kind() == ErrorKind::NotFound => return Ok(None),
        held => held?,
    };
    if metadata.is_file() && metadata.permissions().mode() & 0o7777 == 0o755 { digest(path) } else { Ok(None) }
}

pub fn digest(path: &Path) -> io::Result<Option<[u8; 32]>> {
    let mut file = match fs_err::File::open(path) {
        Err(absent) if absent.kind() == ErrorKind::NotFound => return Ok(None),
        open => BufReader::new(open?),
    };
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

fn unpack(root: &Path, executable: &Path, digest: [u8; 32], mut archive: std::fs::File, missing: DownloadError) -> Result<(), DownloadError> {
    archive.rewind()?;
    let root = path::absolute(root)?;
    let parent = root.parent().ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "the archive needs its own directory"))?;
    directories::create(parent)?;
    let staged = tempfile::tempdir_in(parent)?;
    Archive::new(GzDecoder::new(BufReader::new(archive))).unpack(staged.path())?;
    executable_in(staged.path(), executable)?.ok_or(missing)?;
    replacement::replace(&staged.path().join(".sha256"), 0o644, digest.as_slice())?;
    sync_tree(staged.path())?;
    match fs_err::rename(staged.path(), &root) {
        Ok(()) => drop(staged.keep()),
        Err(error) if matches!(error.kind(), ErrorKind::DirectoryNotEmpty | ErrorKind::AlreadyExists) => {
            renameat_with(CWD, staged.path(), CWD, &root, RenameFlags::EXCHANGE).map_err(io::Error::from)?;
            directories::sync(parent)?;
            staged.close()?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(directories::sync(parent)?)
}

fn executable_in(root: &Path, executable: &Path) -> io::Result<bool> {
    let resolved = || -> io::Result<bool> {
        let root = fs_err::canonicalize(root)?;
        let executable = fs_err::canonicalize(root.join(executable))?;
        Ok(executable.starts_with(root) && runnable(&fs_err::metadata(executable)?))
    };
    match resolved() {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        result => result,
    }
}

fn runnable(metadata: &std::fs::Metadata) -> bool { metadata.is_file() && metadata.permissions().mode() & 0o111 != 0 }

fn sync_tree(folder: &Path) -> io::Result<()> {
    for item in fs_err::read_dir(folder)? {
        let item = item?;
        let (path, kind) = (item.path(), item.file_type()?);
        match (kind.is_dir(), kind.is_file()) {
            (true, _) => sync_tree(&path)?,
            (_, true) => fs_err::File::open(path)?.sync_all()?,
            _ => (),
        }
    }
    directories::sync(folder)
}
