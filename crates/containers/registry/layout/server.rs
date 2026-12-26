use std::{io, sync::Arc};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Router, body::Body};
use tokio::net::TcpListener;

use crate::errors::{RegistryError, digest};
use crate::layout::{Blobs, Layout};
use crate::manifest::ContentSource;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Layout {
    pub fn serve(&self, listener: TcpListener) -> impl Future<Output = io::Result<()>> + Send + 'static {
        let routes = Router::new()
            .route("/v2/", get(StatusCode::OK))
            .route("/v2/{repository}/manifests/{digest}", get(get_manifest))
            .route("/v2/{repository}/blobs/{digest}", get(get_blob))
            .with_state(Arc::clone(&self.blobs));
        async move { axum::serve(listener, routes).await }
    }
}

impl IntoResponse for RegistryError {
    fn into_response(self) -> Response { (StatusCode::NOT_FOUND, self.to_string()).into_response() }
}

async fn get_manifest(State(blobs): State<Arc<Blobs>>, Path((_, id)): Path<(String, String)>) -> Result<Response, RegistryError> {
    let document = blobs.manifest(&digest("manifest", &id)?).await?;
    Ok(([(CONTENT_TYPE.as_str(), document.media_type().to_string()), ("docker-content-digest", id)], document.bytes).into_response())
}

async fn get_blob(State(blobs): State<Arc<Blobs>>, Path((_, id)): Path<(String, String)>) -> Result<Response, RegistryError> {
    let held = blobs.locate(digest("blob", &id)?.digest())?;
    Ok(([(CONTENT_LENGTH, held.size().to_string())], Body::from_stream(held.chunks().await?)).into_response())
}
