//! What the engine runs and fetches on first need, over HTTPS at a pinned version with its hash checked, into its own folder (`docs/ARCHITECTURE.md`
//! section 03).

use core::future;
use core::pin::Pin;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;
use hyper::body::Body as _;
use hyper::header::LOCATION;
use hyper::http::uri::InvalidUri;
use hyper::{StatusCode, Uri};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use sha2::{Digest as _, Sha256};
use tar::Archive;
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::AsyncWriteExt as _;
use tokio::task;

/// What a fetch refuses, or fails at.
#[derive(Debug, thiserror::Error)]
pub enum Unfetched {
    #[error("`{url}` answered {status}")]
    Refused { url: &'static str, status: StatusCode },
    /// A redirect of `url` named no URL.
    #[error("`{url}` redirected to no URL")]
    Location { url: &'static str, source: InvalidUri },
    /// The bytes differ from the release the engine pins, so nothing runs or unpacks them.
    #[error("`{url}` answered bytes of SHA-256 {found}, where the engine pins {pinned}")]
    Mismatch { url: &'static str, pinned: &'static str, found: String },
    /// The archive at `url` holds no member at the path the engine reads its program from.
    #[error("`{url}` holds no `{member}`")]
    Unpacked { url: &'static str, member: &'static str },
    #[error(transparent)]
    Request(#[from] hyper_util::client::legacy::Error),
    #[error(transparent)]
    Body(#[from] hyper::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// How a fetched file holds its program.
#[derive(Debug)]
pub enum Packed {
    /// The file is the program.
    Bare,
    /// A gzip tar archive whose member at this path is the program, and nothing else of it is kept.
    Member(&'static str),
    /// A gzip tar archive unpacked whole into the folder, its member at this path the program.
    Whole(&'static str),
}

/// Writes what `url` answers into `file` as each frame arrives, hashing every byte on its way, and returns once their SHA-256 is `sha256`.
///
/// Only an `Ok` lets a caller run or unpack what `file` holds. Redirects are followed to the tenth, as a release on GitHub redirects to its
/// storage. The client trusts this computer's own roots and speaks TLS 1.3 alone, as `rustls` does without its `tls12` feature.
pub async fn fetched(url: &'static str, sha256: &'static str, file: &mut File) -> Result<(), Unfetched> {
    let https = HttpsConnectorBuilder::new().with_native_roots()?.https_only().enable_http1().build();
    let client = Client::builder(TokioExecutor::new()).build::<_, String>(https);
    let mut answer = client.get(Uri::from_static(url)).await?;
    for _ in 0..10 {
        let Some(location) = answer.headers().get(LOCATION).filter(|_| answer.status().is_redirection()) else { break };
        answer = client.get(Uri::try_from(location.as_bytes()).map_err(|source| Unfetched::Location { url, source })?).await?;
    }
    (answer.status() == StatusCode::OK).ok_or(Unfetched::Refused { url, status: answer.status() })?;
    let (mut body, mut digest) = (answer.into_body(), Sha256::new());
    while let Some(frame) = future::poll_fn(|context| Pin::new(&mut body).poll_frame(context)).await {
        if let Some(bytes) = frame?.data_ref() {
            digest.update(bytes);
            file.write_all(bytes).await?;
        }
    }
    file.flush().await?;
    let found = hex::encode(digest.finalize());
    if found == sha256 { Ok(()) } else { Err(Unfetched::Mismatch { url, pinned: sha256, found }) }
}

/// Places the program `url` holds at `into` under `folder`, unless the program there is already the one `sha256` pins.
///
/// The program is made executable and placed by a rename once every other member is in place, so a program present is a fetch whole. The bytes
/// land in a temporary file under `folder`, and an archive among them is read as a stream from that file once its hash is checked (rule 09 of
/// `docs/STANDARD.md` section 02), each member in the archive's order, `tar` refusing one that would land outside `folder`. A failure leaves no
/// partial file behind. After the program, its receipt `<into>.sha256` is placed by a rename of its own, holding the SHA-256 that fetch was
/// checked against, so a call reads those 64 bytes alone where the pin is unchanged, and a pin changed since, or a fetch cut short between the
/// two renames, fetches again (decision 413).
pub async fn installed(url: &'static str, sha256: &'static str, folder: &Path, into: &'static str, packed: Packed) -> Result<(), Unfetched> {
    let program = folder.join(into);
    let receipt = program.with_added_extension("sha256");
    let received = match fs_err::tokio::read(&receipt).await {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Vec::new(),
        read => read?,
    };
    if received == sha256.as_bytes() {
        return Ok(());
    }
    let place = program.parent().unwrap_or(folder);
    fs_err::tokio::create_dir_all(place).await?;
    let file = NamedTempFile::new_in(place)?;
    fetched(url, sha256, &mut File::from_std(file.reopen()?)).await?;
    // The program `member` of the archive, copied into a temporary file beside its place, with every other member unpacked inside `rest`.
    let unpacked = async |archived: NamedTempFile, member: &'static str, rest: Option<PathBuf>| -> Result<NamedTempFile, Unfetched> {
        let place = place.to_owned();
        task::spawn_blocking(move || {
            let (mut archive, mut held) = (Archive::new(GzDecoder::new(archived.reopen()?)), NamedTempFile::new_in(place)?);
            let found = archive.entries()?.try_fold(false, |found, entry| {
                let mut entry = entry?;
                match &rest {
                    _ if *entry.path_bytes() == *member.as_bytes() => io::copy(&mut entry, &mut held).map(|_| true),
                    Some(rest) => entry.unpack_in(rest).map(|_| found),
                    None => Ok(found),
                }
            })?;
            found.then_some(held).ok_or(Unfetched::Unpacked { url, member })
        })
        .await
        .map_err(io::Error::from)?
    };
    let held = match packed {
        Packed::Bare => file,
        Packed::Member(member) => unpacked(file, member, None).await?,
        Packed::Whole(member) => unpacked(file, member, Some(folder.to_owned())).await?,
    };
    held.as_file().set_permissions(Permissions::from_mode(0o755))?;
    held.persist(&program).map_err(|error| error.error)?;
    let stamped = NamedTempFile::new_in(place)?;
    fs_err::tokio::write(stamped.path(), sha256).await?;
    stamped.persist(&receipt).map_err(|error| error.error)?;
    Ok(())
}
