use core::future::ready;
use std::io;
use std::path::Path;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use futures::stream;
use serde_json::{Value, json};
use tokio::net::UnixListener;
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn serve(socket: &Path, answer: impl Fn(Method, Uri, Bytes) -> Response + Clone + Send + Sync + 'static) -> io::Result<AbortOnDropHandle<io::Result<()>>> {
    let router = Router::new().fallback(move |method, uri, body| ready(answer(method, uri, body)));
    Ok(AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(socket)?, router).into_future())))
}

pub(super) fn found(metadata: &Value) -> Response { ([(header::ETAG, "\"v1\"")], json!({"type": "sync", "metadata": metadata}).to_string()).into_response() }

pub(super) fn refused(status: StatusCode, message: &str) -> Response { (status, json!({"type": "error", "error_code": status.as_u16(), "error": message}).to_string()).into_response() }

pub(super) fn submitted(receipt: Option<Uuid>) -> Response {
    let body = match receipt {
        Some(id) => json!({"type": "async", "operation": format!("/1.0/operations/{id}"), "metadata": {"id": id, "status_code": 103, "err": ""}}).to_string().into(),
        None => Body::from_stream(stream::iter([Err::<Bytes, _>(io::Error::from(io::ErrorKind::ConnectionReset))])),
    };
    (StatusCode::ACCEPTED, body).into_response()
}
