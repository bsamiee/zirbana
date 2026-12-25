use std::io;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::serve::Listener;
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use http_range_header::{RangeUnsatisfiableError, parse_range_header};
use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use itertools::Itertools;
use serde_json::json;
use tokio::net::TcpListener;

use crate::errors::{RegistryError, digest};
use crate::layout::{Blobs, Layout};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Layout {
    pub fn serve(&self, listener: TcpListener) -> impl Future<Output = io::Result<()>> + Send + 'static {
        let routes = Router::new().route("/v2/", get(StatusCode::OK)).route("/v2/{*content}", get(content)).with_state(Arc::clone(self.content()));
        let connections = stream::unfold(listener, async |mut listener| Some((Listener::accept(&mut listener).await.0, listener)));
        connections.map(Ok).try_for_each_concurrent(None, move |connection| {
            let service = TowerToHyperService::new(routes.clone());
            http1::Builder::new().serve_connection(TokioIo::new(connection), service).map(|_ended| Ok(()))
        })
    }
}

async fn content(State(blobs): State<Arc<Blobs>>, Path(path): Path<String>, headers: HeaderMap) -> Response {
    let answered = match path.rsplitn(3, '/').collect_array() {
        Some([id, "manifests", _]) => manifest(&blobs, id).await.map_err(|error| ("MANIFEST_UNKNOWN", error)),
        Some([id, "blobs", _]) => blob(&blobs, id, &headers).await.map_err(|error| ("BLOB_UNKNOWN", error)),
        _ => Ok(StatusCode::NOT_FOUND.into_response()),
    };
    answered.unwrap_or_else(|(absent, error)| {
        let (status, code) = match error {
            RegistryError::Layout { .. } => (StatusCode::NOT_FOUND, absent),
            RegistryError::Digest { .. } => (StatusCode::BAD_REQUEST, "DIGEST_INVALID"),
            _ => (StatusCode::INTERNAL_SERVER_ERROR, "UNKNOWN"),
        };
        let refusal = json!({ "errors": [{ "code": code, "message": error.to_string() }] });
        (status, [(CONTENT_TYPE, "application/json")], refusal.to_string()).into_response()
    })
}

async fn manifest(blobs: &Blobs, id: &str) -> Result<Response, RegistryError> {
    let document = blobs.document(&digest("manifest", id)?, None).await?;
    Ok(([(CONTENT_TYPE.as_str(), document.media_type().as_ref()), ("docker-content-digest", id)], document.bytes).into_response())
}

async fn blob(blobs: &Blobs, id: &str, headers: &HeaderMap) -> Result<Response, RegistryError> {
    let (offset, size) = blobs.span(&digest("blob", id)?)?;
    let requested = headers.get(RANGE).and_then(|range| parse_range_header(range.to_str().ok()?).ok()).map(|ranges| ranges.validate(size));
    match requested {
        Some(Err(RangeUnsatisfiableError::Unsatisfiable)) => Ok((StatusCode::RANGE_NOT_SATISFIABLE, [(CONTENT_RANGE, format!("bytes */{size}"))]).into_response()),
        requested => {
            let range = requested.and_then(Result::ok).and_then(|ranges| ranges.into_iter().exactly_one().ok());
            let (status, start, length) = range.as_ref().map_or((StatusCode::OK, 0, size), |bounds| (StatusCode::PARTIAL_CONTENT, *bounds.start(), bounds.end() - bounds.start() + 1));
            let partial = range.map(|bounds| [(CONTENT_RANGE, format!("bytes {}-{}/{size}", bounds.start(), bounds.end()))]);
            let described = [(CONTENT_TYPE, "application/octet-stream"), (ACCEPT_RANGES, "bytes")];
            let body = Body::from_stream(blobs.chunks((offset + start, length)).await?);
            Ok((status, described, partial, [("docker-content-digest", id)], [(CONTENT_LENGTH, length.to_string())], body).into_response())
        }
    }
}
