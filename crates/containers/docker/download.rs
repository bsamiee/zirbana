use core::pin::pin;
use std::fs::Permissions;
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::{io, path};

use atomic_write_file::AtomicWriteFile;
use atomic_write_file::unix::OpenOptionsExt as _;
use flate2::read::GzDecoder;
use futures::future;
use futures::future::Either;
use hmac_sha256::Hash;
use http::{Request, Response};
use http_body_util::BodyExt as _;
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode};
use tar::{Archive, EntryType};
use tokio::io::{AsyncRead, AsyncWrite};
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
    let answer = match future::select(pin!(exchange), pin!(connection)).await {
        Either::Left((answer, _)) => answer,
        Either::Right((Err(closed), _)) => Err(closed),
        Either::Right((Ok(()), pending)) => pending.await,
    };
    answer.map_err(broken)
}

pub fn client(redirects: Policy) -> Result<Client, DockerError> { Client::builder().https_only(true).redirect(redirects).no_proxy().build().map_err(DockerError::Client) }

pub async fn fetched(url: &'static str, sha256: [u8; 32]) -> Result<Vec<u8>, DockerError> {
    let call = Call::Fetch { url };
    let sent = |source| DockerError::Sent { call: call.clone(), source };
    let answer = client(Policy::default())?.get(url).send().await.map_err(sent)?;
    let status = answer.status();
    let bytes = answer.bytes().await.map_err(sent)?;
    (status == StatusCode::OK).ok_or_else(|| DockerError::Answered { call, status, body: String::from_utf8_lossy(&bytes).into_owned() })?;
    let found = Hash::hash(&bytes);
    if found == sha256 { Ok(bytes.into()) } else { Err(DockerError::Mismatch { url, pinned: sha256, found }) }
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
    let program = match &packed {
        Packed::File { program } => program.clone(),
        Packed::Tarball { root, member } => root.join(member),
    };
    let receipt = program.with_added_extension("sha256");
    let received = match fs_err::tokio::read(&receipt).await {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Vec::new(),
        read => read?,
    };
    if received == sha256 && fs_err::tokio::try_exists(&program).await? {
        Ok(())
    } else {
        let bytes = fetched(url, sha256).await?;
        let stamped = task::spawn_blocking(move || -> Result<(), DockerError> {
            match packed {
                Packed::File { program: _ } => staged(&program, 0o755, bytes.as_slice())?,
                Packed::Tarball { root, member } => unpacked(bytes.as_slice(), &root, Path::new(member))?.ok_or(DockerError::Unpacked { url, member })?,
            }
            Ok(staged(&receipt, 0o644, sha256.as_slice())?)
        });
        stamped.await.map_err(io::Error::from)?
    }
}

pub fn staged<R>(file: &Path, mode: u32, mut source: R) -> io::Result<()>
where R: Read {
    let file = path::absolute(file)?;
    let folder = file.parent().unwrap_or(&file);
    let missing = folder.ancestors().map(fs_err::exists).take_while(|held| !matches!(held, Ok(true))).try_fold(0, |count, held| held.map(|_| count + 1))?;
    fs_err::create_dir_all(folder)?;
    folder.ancestors().skip(1).take(missing).try_for_each(|parent| fs_err::File::open(parent)?.sync_all())?;
    let mut staged = AtomicWriteFile::options().preserve_mode(false).mode(mode).open(&file)?;
    io::copy(&mut source, &mut staged)?;
    staged.set_permissions(Permissions::from_mode(mode))?;
    staged.commit()
}
