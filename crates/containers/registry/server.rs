use std::io;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tokio::net::TcpListener;

use crate::errors::{self, RegistryError};
use crate::layout::{Blobs, Layout};

// --- [TYPES] ---------------------------------------------------------------------------

impl IntoResponse for RegistryError {
    fn into_response(self) -> Response { (StatusCode::NOT_FOUND, self.to_string()).into_response() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Layout {
    pub fn serve(&self, listener: TcpListener) -> impl Future<Output = io::Result<()>> + Send + 'static {
        let routes = Router::new()
            .route("/v2/", get(StatusCode::OK))
            .route("/v2/{repository}/manifests/{digest}", get(manifest))
            .route("/v2/{repository}/blobs/{digest}", get(blob))
            .with_state(Arc::clone(self.content()));
        async move { axum::serve(listener, routes).await }
    }
}

async fn manifest(State(blobs): State<Arc<Blobs>>, Path((_, id)): Path<(String, String)>) -> Result<Response, RegistryError> {
    let document = blobs.document(&errors::digest("manifest", &id)?).await?;
    Ok(([(CONTENT_TYPE.as_str(), document.media_type().to_string()), ("docker-content-digest", id)], document.bytes).into_response())
}

async fn blob(State(blobs): State<Arc<Blobs>>, Path((_, id)): Path<(String, String)>) -> Result<Response, RegistryError> {
    let held = blobs.locate(errors::digest("blob", &id)?.digest())?;
    Ok(([(CONTENT_LENGTH, held.size().to_string())], Body::from_stream(held.chunks().await?)).into_response())
}
