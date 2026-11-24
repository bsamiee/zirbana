//! What the engine runs and fetches on first need, over HTTPS at a pinned version with its hash checked (`docs/ARCHITECTURE.md` section 03).

use core::future;
use core::pin::Pin;
use std::io;

use hyper::body::Body as _;
use hyper::{StatusCode, Uri};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use sha2::{Digest as _, Sha256};
use tokio::fs::File;
use tokio::io::AsyncWriteExt as _;

/// What a fetch refuses, or fails at.
#[derive(Debug, thiserror::Error)]
pub enum Unfetched {
    #[error("`{url}` answered {status}")]
    Refused { url: &'static str, status: StatusCode },
    /// The bytes differ from the release the engine pins, so nothing runs them.
    #[error("`{url}` answered bytes of SHA-256 {found}, where the engine pins {pinned}")]
    Mismatch { url: &'static str, pinned: &'static str, found: String },
    #[error(transparent)]
    Request(#[from] hyper_util::client::legacy::Error),
    #[error(transparent)]
    Body(#[from] hyper::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Writes what `url` answers into `file` as each frame arrives, hashing every byte on its way, and returns once their SHA-256 is `sha256`.
///
/// Only an `Ok` lets a caller run what `file` holds. The client trusts this computer's own roots and speaks TLS 1.3 alone, as `rustls` does
/// without its `tls12` feature.
pub async fn fetched(url: &'static str, sha256: &'static str, file: &mut File) -> Result<(), Unfetched> {
    let https = HttpsConnectorBuilder::new().with_native_roots()?.https_only().enable_http1().build();
    let answer = Client::builder(TokioExecutor::new()).build::<_, String>(https).get(Uri::from_static(url)).await?;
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
