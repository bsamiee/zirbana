use core::time::Duration;
use std::borrow::Cow;
use std::fs::Permissions;
use std::io::Seek;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::{io, path};

use flate2::bufread::GzDecoder;
use hmac_sha256::Hash;
use reqwest::{Client, StatusCode};
use tar::Archive;
use tokio::io::{AsyncWrite, AsyncWriteExt, BufWriter};
use tokio::task;

use crate::errors::DockerError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) enum Packed {
    File { program: PathBuf },
    Tarball { root: PathBuf, member: &'static str },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn fetched(url: &'static str, sha256: [u8; 32]) -> Result<Vec<u8>, DockerError> {
    download(url, sha256, |hint| {
        let mut bytes = Vec::new();
        if let Some(size) = hint.and_then(|size| usize::try_from(size).ok()) {
            drop(bytes.try_reserve_exact(size));
        }
        bytes
    })
    .await
}

async fn download<W: AsyncWrite + Unpin>(url: &'static str, sha256: [u8; 32], open: impl FnOnce(Option<u64>) -> W) -> Result<W, DockerError> {
    static HTTP: OnceLock<Client> = OnceLock::new();
    let sent = |source| DockerError::Sent { url, source };
    let client = HTTP.get_or_try_init(|| Client::builder().https_only(true).connect_timeout(Duration::from_secs(15)).read_timeout(Duration::from_secs(60)).build().map_err(DockerError::Client))?;
    let mut answer = client.get(url).send().await.map_err(sent)?;
    match answer.status() {
        StatusCode::OK => {
            let mut target = open(answer.content_length());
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
            let body = answer.bytes().await.unwrap_or_default();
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
        let placing = match packed {
            Packed::File { program } => {
                let installer = task::spawn_blocking(move || zirbana_filesystem::stage(&program, 0o755)).await.map_err(io::Error::from)??;
                let output = tokio::fs::File::from_std(installer.try_clone()?);
                drop(download(url, sha256, |_| BufWriter::new(output)).await?);
                task::spawn_blocking(move || {
                    installer.set_permissions(Permissions::from_mode(0o755))?;
                    unstamp(&receipt)?;
                    installer.commit()?;
                    zirbana_filesystem::replace(&receipt, 0o644, sha256.as_slice()).map_err(DockerError::from)
                })
            }
            Packed::Tarball { root, member } => {
                let scratch = tokio::fs::File::from_std(tempfile::tempfile()?);
                let mut file = download(url, sha256, |_| BufWriter::new(scratch)).await?.into_inner().into_std().await;
                task::spawn_blocking(move || {
                    file.rewind()?;
                    let mut unpack = Archive::new(GzDecoder::new(io::BufReader::new(file)));
                    let root = path::absolute(&root)?;
                    zirbana_filesystem::create_dir_all(&root)?;
                    let unpacked = tempfile::tempdir_in(&root)?;
                    unpack.unpack(unpacked.path())?;
                    let ready = match fs_err::metadata(unpacked.path().join(member)) {
                        Ok(metadata) if metadata.is_file() && metadata.permissions().mode() & 0o111 != 0 => Ok(()),
                        Ok(_) => Err(DockerError::Unpacked { url, member }),
                        Err(source) if source.kind() == io::ErrorKind::NotFound => Err(DockerError::Unpacked { url, member }),
                        Err(source) => Err(source.into()),
                    };
                    ready?;
                    unstamp(&receipt)?;
                    placed(unpacked.path(), &root)?;
                    zirbana_filesystem::replace(&receipt, 0o644, sha256.as_slice()).map_err(DockerError::from)
                })
            }
        };
        placing.await.map_err(io::Error::from)?
    }
}

fn unstamp(receipt: &Path) -> io::Result<()> {
    match fs_err::remove_file(receipt) {
        Ok(()) => fs_err::File::open(receipt.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new(".")))?.sync_all(),
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(source),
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
