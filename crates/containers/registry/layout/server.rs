use std::{io, sync::Arc};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Router, body::Body};
use tokio::net::TcpListener;

use crate::content::Content;
use crate::errors::RegistryError;
use crate::layout::{Layout, missing};
use crate::reference::digest;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Layout {
    pub fn serve(&self, listener: TcpListener) -> impl Future<Output = io::Result<()>> + Send + 'static {
        let routes = Router::new().route("/v2/", get(StatusCode::OK)).route("/v2/{*content}", get(get_content)).with_state(Arc::new(self.clone()));
        async move { axum::serve(listener, routes).await }
    }
}

impl IntoResponse for RegistryError {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Digest { .. } | Self::Layout { .. } => StatusCode::NOT_FOUND,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, self.to_string()).into_response()
    }
}

async fn get_content(State(layout): State<Arc<Layout>>, Path(path): Path<String>) -> Result<Response, RegistryError> {
    match *path.rsplitn(3, '/').collect::<Vec<_>>() {
        [id, "manifests", _] => {
            let document = layout.manifest(&digest("manifest", id)?).await?;
            Ok(([(CONTENT_TYPE.as_str(), document.media_type().to_string()), ("docker-content-digest", document.digest.to_string())], document.bytes).into_response())
        }
        [id, "blobs", _] => {
            let blob = layout.get(&digest("blob", id)?)?;
            Ok(([(CONTENT_LENGTH, blob.size().to_string())], Body::from_stream(blob.open().await?)).into_response())
        }
        _ => Err(missing(&path)),
    }
}
