use core::{error::Error, future::ready};

use axum::body::Body;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use http_body_util::{BodyExt, Full};
use prost::Message;
use serde_json::json;
use tokio::task::JoinError;
use tonic::{Code, Status};
use tonic_types::{BadRequest, StatusExt};

use crate::protocol::encoding::excerpt;
use crate::protocol::exchange::{ExportResponse, PartialSuccess, STORE_ID};
use crate::{Acceptance, Protocol, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
#[non_exhaustive]
pub enum Refusal {
    #[error("Expected OTLP in protobuf or JSON, plain or packed with gzip")]
    Format,
    #[error("Expected at most {limit} bytes")]
    Size { limit: u64 },
    #[error("{0}")]
    Content(String),
    #[error("Request ended before its body")]
    Interrupted,
    #[error("Telemetry receiver is busy")]
    Capacity,
    #[error("Timed out receiving and storing OTLP telemetry")]
    Time,
    #[error("Could not store OTLP telemetry")]
    Storage(#[source] Box<dyn Error + Send + Sync>),
}

impl Refusal {
    pub(super) fn malformed(source: impl Into<Box<dyn Error + Send + Sync>>) -> Self { Self::Content(excerpt(&source.into().to_string()).unwrap_or_default()) }
}

impl From<JoinError> for Refusal {
    fn from(stopped: JoinError) -> Self { Self::Storage(stopped.into()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn reply(signal: Signal, protocol: Protocol, outcome: Result<Acceptance, Refusal>) -> Response {
    let media = [(CONTENT_TYPE, protocol.content_type())];
    match outcome {
        Ok(Acceptance { store, rejected, message }) => {
            let partial_success = (rejected > 0 || message.is_some()).then(|| PartialSuccess { rejected: rejected.cast_signed(), error_message: message.unwrap_or_default() });
            let response = match protocol {
                Protocol::Grpc | Protocol::HttpProtobuf => ExportResponse { partial_success }.encode_to_vec(),
                Protocol::HttpJson => {
                    let rejected_records = match signal {
                        Signal::Metrics => "rejectedDataPoints",
                        Signal::Logs => "rejectedLogRecords",
                        Signal::Traces => "rejectedSpans",
                    };
                    let partial = partial_success.map(|partial| json!({ "partialSuccess": { rejected_records: partial.rejected.to_string(), "errorMessage": partial.error_message } }));
                    partial.unwrap_or_else(|| json!({})).to_string().into_bytes()
                }
            };
            let ended = (protocol == Protocol::Grpc).then(|| Ok(HeaderMap::from_iter([(HeaderName::from_static("grpc-status"), HeaderValue::from_static("0"))])));
            let body = protocol.pack(response.into(), false).map(|body| Body::new(Full::new(body).with_trailers(ready(ended))));
            (media, store.map(|id| [(STORE_ID, id.to_string())]), body.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)).into_response()
        }
        Err(refusal) => {
            let (code, status) = match &refusal {
                Refusal::Format => (Code::Unimplemented, StatusCode::UNSUPPORTED_MEDIA_TYPE),
                Refusal::Size { .. } => (Code::ResourceExhausted, StatusCode::PAYLOAD_TOO_LARGE),
                Refusal::Content(_) => (Code::InvalidArgument, StatusCode::BAD_REQUEST),
                Refusal::Interrupted | Refusal::Capacity | Refusal::Time | Refusal::Storage(_) => (Code::Unavailable, StatusCode::SERVICE_UNAVAILABLE),
            };
            let message = refusal.to_string();
            let problem = if let Refusal::Content(problem) = refusal { Some(problem) } else { None };
            let refused = match protocol {
                Protocol::Grpc | Protocol::HttpProtobuf => {
                    let refused = Status::with_error_details_vec(code, message, problem.map(|problem| BadRequest::with_violation("", problem).into()));
                    if protocol == Protocol::Grpc { refused.into_http() } else { (status, media, refused.details().to_vec()).into_response() }
                }
                Protocol::HttpJson => {
                    let details = problem.map(|problem| json!({ "@type": BadRequest::TYPE_URL, "fieldViolations": [{ "description": problem }] }));
                    (status, axum::Json(json!({ "code": i32::from(code), "message": message, "details": details.as_slice() }))).into_response()
                }
            };
            ([("accept-encoding", "gzip"), ("grpc-accept-encoding", "gzip")], refused).into_response()
        }
    }
}
