use core::pin::pin;
use std::fs::Permissions;
use std::io::{self, Read};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{self, Path, PathBuf};

use atomic_write_file::AtomicWriteFile;
use atomic_write_file::unix::OpenOptionsExt as _;
use flate2::read::GzDecoder;
use futures::future::{self, Either};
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

use crate::{Call, DriverError};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) enum Packed {
    File { program: PathBuf },
    Tarball { root: PathBuf, member: &'static str },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn exchanged<S>(stream: S, call: &Call, request: Request<String>) -> Result<Response<Bytes>, DriverError>
where S: AsyncRead + AsyncWrite + Unpin {
    let broken = |source| DriverError::Exchange { call: call.clone(), source };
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

pub(crate) fn client(redirects: Policy) -> Result<Client, DriverError> { Client::builder().https_only(true).redirect(redirects).no_proxy().build().map_err(DriverError::Client) }

pub(crate) async fn fetched(url: &'static str, sha256: [u8; 32]) -> Result<Vec<u8>, DriverError> {
    let call = Call::Fetch { url };
    let sent = |source| DriverError::Sent { call: call.clone(), source };
    let answer = client(Policy::default())?.get(url).send().await.map_err(sent)?;
    let status = answer.status();
    let bytes = answer.bytes().await.map_err(sent)?;
    if status != StatusCode::OK {
        return Err(DriverError::Answered { call, status, body: String::from_utf8_lossy(&bytes).into_owned() });
    }
    let found = Hash::hash(&bytes);
    if found == sha256 { Ok(bytes.into()) } else { Err(DriverError::Mismatch { url, pinned: sha256, found }) }
}

pub(crate) async fn installed(url: &'static str, sha256: [u8; 32], packed: Packed) -> Result<(), DriverError> {
    fn unpacked<R>(source: R, root: &Path, member: &Path) -> io::Result<bool>
    where R: Read {
        Archive::new(GzDecoder::new(source)).entries()?.try_fold(false, |held, entry| {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();
            let placed = match entry.header().entry_type() {
                EntryType::Regular => written(&root.join(&path), entry.header().mode()?, entry),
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
        return Ok(());
    }
    let bytes = fetched(url, sha256).await?;
    let stamped = task::spawn_blocking(move || -> Result<(), DriverError> {
        match packed {
            Packed::File { program: _ } => written(&program, 0o755, bytes.as_slice())?,
            Packed::Tarball { root, member } => unpacked(bytes.as_slice(), &root, Path::new(member))?.ok_or(DriverError::Unpacked { url, member })?,
        }
        Ok(written(&receipt, 0o644, sha256.as_slice())?)
    });
    stamped.await.map_err(io::Error::from)?
}

pub(crate) fn written<R>(file: &Path, mode: u32, mut source: R) -> io::Result<()>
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
