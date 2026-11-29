use core::pin::pin;
use core::time::Duration;
use std::fs::Permissions;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;
use futures::future::{self, Either};
use hmac_sha256::Hash;
use http::header::{LOCATION, ToStrError};
use http::{Request, Response, StatusCode};
use http_body_util::BodyExt as _;
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioIo;
use tar::{Archive, EntryType};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::task;
use url::Url;
use zirbana_store::{requested, written};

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

pub(crate) async fn fetched(client: &Client<HttpsConnector<HttpConnector>, String>, url: &'static str, sha256: [u8; 32]) -> Result<Vec<u8>, DriverError> {
    const SILENCE: Duration = Duration::from_secs(30);
    let call = Call::Fetch { url };
    let got = async |at: &Url| -> Result<Response<Bytes>, DriverError> {
        let request = Request::get(at.as_str()).body(String::new()).map_err(|source| DriverError::Request { call: call.clone(), source })?;
        requested(client, SILENCE, request).await.map_err(|source| DriverError::Sent { call: call.clone(), source })
    };
    #[expect(clippy::expect_used, reason = "Each URL `fetched` reads is a pin of the engine's own, an absolute `https` URL")]
    let mut at = Url::parse(url).expect("an absolute URL");
    let mut answer = got(&at).await?;
    for _ in 0..10 {
        let Some(location) = answer.headers().get(LOCATION).filter(|_| answer.status().is_redirection()) else { break };
        let named = location.to_str().map_err(|ToStrError { .. }| DriverError::Headerless { call: call.clone(), header: LOCATION })?;
        at = at.join(named).map_err(|source| DriverError::Redirected { url, source })?;
        answer = got(&at).await?;
    }
    if answer.status() != StatusCode::OK {
        return Err(DriverError::Answered { call, status: answer.status(), body: String::from_utf8_lossy(answer.body()).into_owned() });
    }
    let bytes = Vec::from(answer.into_body());
    let found = Hash::hash(&bytes);
    if found == sha256 { Ok(bytes) } else { Err(DriverError::Mismatch { url, pinned: sha256, found }) }
}

pub(crate) async fn installed(client: &Client<HttpsConnector<HttpConnector>, String>, url: &'static str, sha256: [u8; 32], packed: Packed) -> Result<(), DriverError> {
    fn unpacked<R>(source: R, root: &Path, member: &Path) -> io::Result<bool>
    where R: Read {
        Archive::new(GzDecoder::new(source)).entries()?.try_fold(false, |held, entry| {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();
            let placed = match entry.header().entry_type() {
                EntryType::Regular => written(&root.join(&path), Permissions::from_mode(entry.header().mode()?), entry),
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
    let bytes = fetched(client, url, sha256).await?;
    let stamped = task::spawn_blocking(move || -> Result<(), DriverError> {
        match packed {
            Packed::File { program: _ } => written(&program, Permissions::from_mode(0o755), bytes.as_slice())?,
            Packed::Tarball { root, member } => unpacked(bytes.as_slice(), &root, Path::new(member))?.ok_or(DriverError::Unpacked { url, member })?,
        }
        Ok(written(&receipt, Permissions::from_mode(0o644), sha256.as_slice())?)
    });
    stamped.await.map_err(io::Error::from)?
}
