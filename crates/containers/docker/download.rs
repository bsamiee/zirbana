use core::time::Duration;
use std::borrow::Cow;
use std::fs::Permissions;
use std::io::{Read, Seek};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::{io, path};

use atomic_write_file::{AtomicWriteFile, unix};
use flate2::read::GzDecoder;
use hmac_sha256::Hash;
use reqwest::{Client, StatusCode};
use tar::Archive;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::task;

use crate::error::DockerError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) enum Packed {
    File { program: PathBuf },
    Tarball { root: PathBuf, member: &'static str },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn fetched(url: &'static str, sha256: [u8; 32]) -> Result<Vec<u8>, DockerError> { download(url, sha256, Vec::new()).await }

async fn download<W: AsyncWrite + Unpin>(url: &'static str, sha256: [u8; 32], mut target: W) -> Result<W, DockerError> {
    static HTTP: OnceLock<Client> = OnceLock::new();
    let sent = |source| DockerError::Sent { url, source };
    let client = HTTP.get_or_try_init(|| Client::builder().https_only(true).connect_timeout(Duration::from_secs(15)).read_timeout(Duration::from_secs(60)).build().map_err(DockerError::Client))?;
    let mut answer = client.get(url).send().await.map_err(sent)?;
    match answer.status() {
        StatusCode::OK => {
            let mut hash = Hash::new();
            while let Some(chunk) = answer.chunk().await.map_err(sent)? {
                hash.update(&chunk);
                target.write_all(&chunk).await?;
            }
            target.flush().await?;
            let found = hash.finalize();
            (found == sha256).then_some(target).ok_or(DockerError::Mismatch { url, pinned: sha256, found })
        }
        status => {
            let body = answer.bytes().await.map_err(sent)?;
            Err(DockerError::Answered { url, status, body: String::from_utf8_lossy(&body).into_owned() })
        }
    }
}

pub(crate) async fn installed(url: &'static str, sha256: [u8; 32], packed: Packed) -> Result<(), DockerError> {
    let executable = match &packed {
        Packed::File { program } => Cow::Borrowed(program.as_path()),
        Packed::Tarball { root, member } => Cow::Owned(root.join(member)),
    };
    let receipt = executable.with_added_extension("sha256");
    let received = match fs_err::tokio::read(&receipt).await {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Vec::new(),
        read => read?,
    };
    if received == sha256 && fs_err::tokio::try_exists(&executable).await? {
        Ok(())
    } else {
        let stamp = move || staged(&receipt, 0o644, sha256.as_slice()).map_err(DockerError::from);
        let placing = match packed {
            Packed::File { program } => {
                let installer = task::spawn_blocking(move || staging(&program, 0o755)).await.map_err(io::Error::from)??;
                drop(download(url, sha256, tokio::fs::File::from_std(installer.try_clone()?)).await?);
                task::spawn_blocking(move || {
                    installer.set_permissions(Permissions::from_mode(0o755))?;
                    installer.commit()?;
                    stamp()
                })
            }
            Packed::Tarball { root, member } => {
                let scratch = tokio::fs::File::from_std(tempfile::tempfile()?);
                let mut file = download(url, sha256, scratch).await?.into_std().await;
                task::spawn_blocking(move || {
                    file.rewind()?;
                    let mut unpack = Archive::new(GzDecoder::new(file));
                    fs_err::create_dir_all(&root)?;
                    let staged = tempfile::tempdir_in(&root)?;
                    unpack.unpack(staged.path())?;
                    let ready = match fs_err::metadata(staged.path().join(member)) {
                        Ok(metadata) if metadata.is_file() && metadata.permissions().mode() & 0o111 != 0 => Ok(()),
                        Ok(_) => Err(DockerError::Unpacked { url, member }),
                        Err(source) if source.kind() == io::ErrorKind::NotFound => Err(DockerError::Unpacked { url, member }),
                        Err(source) => Err(source.into()),
                    };
                    ready?;
                    let checksum = root.join(member).with_added_extension("sha256");
                    match fs_err::remove_file(checksum) {
                        Err(absent) if absent.kind() == io::ErrorKind::NotFound => (),
                        removed => removed?,
                    }
                    placed(staged.path(), &root)?;
                    stamp()
                })
            }
        };
        placing.await.map_err(io::Error::from)?
    }
}

fn placed(source: &Path, destination: &Path) -> io::Result<()> {
    fs_err::create_dir_all(destination)?;
    for item in fs_err::read_dir(source)? {
        let item = item?;
        let target = destination.join(item.file_name());
        match item.file_type()? {
            entry if entry.is_dir() => placed(&item.path(), &target)?,
            entry => {
                if entry.is_file() {
                    fs_err::File::open(item.path())?.sync_all()?;
                }
                fs_err::rename(item.path(), target)?;
            }
        }
    }
    fs_err::File::open(destination)?.sync_all()
}

pub(crate) fn staged<R>(file: &Path, mode: u32, mut source: R) -> io::Result<()>
where R: Read {
    let mut staged = staging(file, mode)?;
    io::copy(&mut source, &mut staged)?;
    staged.set_permissions(Permissions::from_mode(mode))?;
    staged.commit()
}

fn staging(file: &Path, mode: u32) -> io::Result<AtomicWriteFile> {
    let file = path::absolute(file)?;
    let folder = file.parent().unwrap_or(&file);
    let missing = folder.ancestors().map(fs_err::exists).take_while(|held| !matches!(held, Ok(true))).try_fold(0, |count, held| held.map(|_| count + 1))?;
    fs_err::create_dir_all(folder)?;
    folder.ancestors().skip(1).take(missing).try_for_each(|parent| fs_err::File::open(parent)?.sync_all())?;
    unix::OpenOptionsExt::preserve_mode(&mut AtomicWriteFile::options(), false).mode(mode).open(&file)
}
