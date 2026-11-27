use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use flate2::read::GzDecoder;
use hmac_sha256::Hash;
use http_body_util::BodyExt as _;
use hyper::header::LOCATION;
use hyper::http::uri::InvalidUri;
use hyper::{StatusCode, Uri};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use tar::Archive;
use tempfile::NamedTempFile;
use tokio::io::{AsyncWrite, AsyncWriteExt as _};
use tokio::task;

#[derive(Debug, thiserror::Error)]
pub enum Unfetched {
    #[error("`{url}` answered {status}")]
    Refused { url: &'static str, status: StatusCode },
    #[error("`{url}` redirected to no URL")]
    Location { url: &'static str, source: InvalidUri },
    #[error("`{url}` answered bytes of SHA-256 {found}, where the engine pins {pinned}")]
    Mismatch { url: &'static str, pinned: &'static str, found: String },
    #[error("`{url}` holds no `{member}`")]
    Unpacked { url: &'static str, member: &'static str },
    #[error(transparent)]
    Request(#[from] hyper_util::client::legacy::Error),
    #[error(transparent)]
    Body(#[from] hyper::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[derive(Debug)]
pub enum Packed {
    Bare,
    Whole(&'static str),
}

pub(crate) fn client() -> io::Result<Client<HttpsConnector<HttpConnector>, String>> {
    Ok(Client::builder(TokioExecutor::new()).build(HttpsConnectorBuilder::new().with_native_roots()?.https_only().enable_http1().build()))
}

pub async fn fetched(url: &'static str, sha256: &'static str, file: &mut (impl AsyncWrite + Unpin)) -> Result<(), Unfetched> {
    let client = client()?;
    let mut answer = client.get(Uri::from_static(url)).await?;
    for _ in 0..10 {
        let Some(location) = answer.headers().get(LOCATION).filter(|_| answer.status().is_redirection()) else { break };
        answer = client.get(Uri::try_from(location.as_bytes()).map_err(|source| Unfetched::Location { url, source })?).await?;
    }
    (answer.status() == StatusCode::OK).ok_or(Unfetched::Refused { url, status: answer.status() })?;
    let (mut body, mut digest) = (answer.into_body(), Hash::new());
    while let Some(frame) = body.frame().await {
        if let Some(bytes) = frame?.data_ref() {
            digest.update(bytes);
            file.write_all(bytes).await?;
        }
    }
    file.flush().await?;
    let found = hex::encode(digest.finalize());
    if found == sha256 { Ok(()) } else { Err(Unfetched::Mismatch { url, pinned: sha256, found }) }
}

pub async fn installed(url: &'static str, sha256: &'static str, folder: &Path, into: &'static str, packed: Packed) -> Result<(), Unfetched> {
    let program = folder.join(into);
    let receipt = program.with_added_extension("sha256");
    let received = match fs_err::tokio::read(&receipt).await {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Vec::new(),
        read => read?,
    };
    if received == sha256.as_bytes() && fs_err::tokio::try_exists(&program).await? {
        return Ok(());
    }
    let place = program.parent().unwrap_or(folder);
    fs_err::tokio::create_dir_all(place).await?;
    let file = NamedTempFile::new_in(place)?;
    fetched(url, sha256, &mut fs_err::tokio::File::from_std(fs_err::File::from_parts(file.reopen()?, file.path()))).await?;
    let held = match packed {
        Packed::Bare => file,
        Packed::Whole(member) => {
            let (place, folder) = (place.to_owned(), folder.to_owned());
            task::spawn_blocking(move || {
                let (mut archive, mut held) = (Archive::new(GzDecoder::new(file.reopen()?)), NamedTempFile::new_in(place)?);
                let found = archive.entries()?.try_fold(false, |found, entry| {
                    let mut entry = entry?;
                    match &folder {
                        _ if *entry.path_bytes() == *member.as_bytes() => io::copy(&mut entry, &mut held).map(|_| true),
                        folder => entry.unpack_in(folder).map(|_| found),
                    }
                })?;
                found.then_some(held).ok_or(Unfetched::Unpacked { url, member })
            })
            .await
            .map_err(io::Error::from)??
        }
    };
    held.as_file().set_permissions(Permissions::from_mode(0o755))?;
    held.persist(&program).map_err(|error| error.error)?;
    let stamped = NamedTempFile::new_in(place)?;
    fs_err::tokio::write(stamped.path(), sha256).await?;
    stamped.persist(&receipt).map_err(|error| error.error)?;
    Ok(())
}
