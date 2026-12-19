use core::pin::pin;
use std::borrow::Cow;
use std::fs::Permissions;
use std::io::{Read, Seek};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::{io, path};

use atomic_write_file::{AtomicWriteFile, unix};
use flate2::read::GzDecoder;
use futures::future::{Either, select};
use hmac_sha256::Hash;
use http::{Request, Response};
use http_body_util::BodyExt;
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode};
use tar::{Archive, EntryType};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::task;

use crate::{Call, DockerError};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub enum Packed {
    File { program: PathBuf },
    Tarball { root: PathBuf, member: &'static str },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn exchanged<S>(stream: S, call: &Call, request: Request<String>) -> Result<Response<Bytes>, DockerError>
where S: AsyncRead + AsyncWrite + Unpin {
    let broken = |source| DockerError::Exchange { call: call.clone(), source };
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.map_err(broken)?;
    let exchange = async {
        let (head, body) = sender.send_request(request).await?.into_parts();
        Ok::<_, hyper::Error>(Response::from_parts(head, body.collect().await?.to_bytes()))
    };
    let answer = match select(pin!(exchange), pin!(connection)).await {
        Either::Left((answer, _)) => answer,
        Either::Right((Err(closed), _)) => Err(closed),
        Either::Right((Ok(()), pending)) => pending.await,
    };
    answer.map_err(broken)
}

pub fn client(redirects: Policy) -> Result<Client, DockerError> { Client::builder().https_only(true).redirect(redirects).no_proxy().build().map_err(DockerError::Client) }

pub async fn fetched(url: &'static str, sha256: [u8; 32]) -> Result<Vec<u8>, DockerError> { download(url, sha256, Vec::new()).await }

async fn download<W: AsyncWrite + Unpin>(url: &'static str, sha256: [u8; 32], mut target: W) -> Result<W, DockerError> {
    static HTTP: OnceLock<Client> = OnceLock::new();
    let call = Call::Fetch { url };
    let sent = |source| DockerError::Sent { call: call.clone(), source };
    let mut answer = HTTP.get_or_try_init(|| client(Policy::default()))?.get(url).send().await.map_err(sent)?;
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
            Err(DockerError::Answered { call, status, body: String::from_utf8_lossy(&body).into_owned() })
        }
    }
}

pub async fn installed(url: &'static str, sha256: [u8; 32], packed: Packed) -> Result<(), DockerError> {
    fn unpacked<R>(source: R, root: &Path, member: &Path) -> io::Result<bool>
    where R: Read {
        Archive::new(GzDecoder::new(source)).entries()?.try_fold(false, |held, entry| {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();
            let placed = match entry.header().entry_type() {
                EntryType::Regular => staged(&root.join(&path), entry.header().mode()?, entry),
                EntryType::Directory => Ok(()),
                _ => entry.unpack_in(root).map(drop),
            };
            placed.map(|()| held || path == member)
        })
    }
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
                    unpacked(file, &root, Path::new(member))?.ok_or(DockerError::Unpacked { url, member })?;
                    stamp()
                })
            }
        };
        placing.await.map_err(io::Error::from)?
    }
}

pub fn staged<R>(file: &Path, mode: u32, mut source: R) -> io::Result<()>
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
