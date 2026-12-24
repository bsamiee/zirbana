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
use walkdir::WalkDir;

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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Download<'_> {
    pub async fn read(&self, client: &Client) -> Result<Vec<u8>, DownloadError> { self.write(client, Vec::new()).await }

    pub async fn install(&self, client: &Client, artifact: Artifact<'_>) -> Result<(), DownloadError> {
        match artifact {
            Artifact::Executable(file) => {
                let file = file.to_owned();
                let digest = self.sha256;
                let staged = blocking(move || if executable_digest(&file)? == Some(digest) { Ok(None) } else { replacement::stage(&file, 0o755).map(Some) }).await?;
                let Some(staged) = staged else { return Ok(()) };
                let output = tokio::fs::File::from_std(staged.try_clone()?);
                drop(self.write(client, BufWriter::new(output)).await?);
                let committing = blocking(move || {
                    staged.set_permissions(Permissions::from_mode(0o755))?;
                    staged.commit()
                });
                Ok(committing.await?)
            }
            Artifact::Archive { root, executable } => {
                let missing = || DownloadError::MissingExecutable { url: self.url.to_owned(), executable: executable.to_owned() };
                let relative = executable.file_name().is_some() && executable.components().all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
                relative.ok_or_else(missing)?;
                let (root, executable, digest) = (root.to_owned(), executable.to_owned(), self.sha256);
                let (folder, program) = (root.clone(), executable.clone());
                let installed = blocking(move || Ok(existing(fs_err::read(folder.join(".sha256")))?.is_some_and(|held| held == digest) && executable_in(&folder, &program)?));
                if installed.await? {
                    return Ok(());
                }
                let scratch = tokio::fs::File::from_std(tempfile::tempfile()?);
                let archive = self.write(client, BufWriter::new(scratch)).await?.into_inner().into_std().await;
                blocking(move || unpack(&root, &executable, digest, archive)).await?.ok_or_else(missing)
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
    let held = existing(fs_err::symlink_metadata(path))?;
    if held.is_some_and(|held| held.is_file() && held.permissions().mode() & 0o7777 == 0o755) { digest(path) } else { Ok(None) }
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

fn unpack(root: &Path, executable: &Path, digest: [u8; 32], mut archive: std::fs::File) -> io::Result<bool> {
    archive.rewind()?;
    let root = path::absolute(root)?;
    let parent = root.parent().ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "the archive needs its own directory"))?;
    directories::create(parent)?;
    let staged = tempfile::tempdir_in(parent)?;
    Archive::new(GzDecoder::new(BufReader::new(archive))).unpack(staged.path())?;
    if !executable_in(staged.path(), executable)? {
        return Ok(false);
    }
    replacement::replace(&staged.path().join(".sha256"), 0o644, digest.as_slice())?;
    WalkDir::new(staged.path()).contents_first(true).into_iter().try_for_each(|entry| match entry? {
        held if held.file_type().is_dir() || held.file_type().is_file() => directories::sync(held.path()),
        _ => Ok(()),
    })?;
    match fs_err::rename(staged.path(), &root) {
        Ok(()) => drop(staged.keep()),
        Err(error) if matches!(error.kind(), ErrorKind::DirectoryNotEmpty | ErrorKind::AlreadyExists) => {
            renameat_with(CWD, staged.path(), CWD, &root, RenameFlags::EXCHANGE)?;
            directories::sync(parent)?;
            staged.close()?;
        }
        Err(error) => return Err(error),
    }
    directories::sync(parent).map(|()| true)
}

fn executable_in(root: &Path, executable: &Path) -> io::Result<bool> {
    let resolved = || -> io::Result<bool> {
        let root = fs_err::canonicalize(root)?;
        let executable = fs_err::canonicalize(root.join(executable))?;
        let held = fs_err::metadata(&executable)?;
        Ok(executable.starts_with(root) && held.is_file() && held.permissions().mode() & 0o111 != 0)
    };
    Ok(existing(resolved())? == Some(true))
}
