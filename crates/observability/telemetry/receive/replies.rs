use axum::body::Body;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderValue, request::Parts};
use axum::response::{IntoResponse, Response};
use futures::stream;
use prost::{Message, bytes::Bytes};
use serde_json::json;
use tonic::Status;
use tonic::codec::{EncodeBody, SingleMessageCompressionOverride};
use tonic_types::BadRequest;

use super::Refusal;
use crate::protocol::exchange::STORE_ID;
use crate::protocol::messages::{ExportResponse, GrpcBytesCodec, PartialSuccess};
use crate::{Acceptance, Protocol, Provenance, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Envelope {
    pub(super) signal: Signal,
    pub(super) protocol: Protocol,
    pub(super) is_compressed: bool,
    pub(super) provenance: Provenance,
}

impl Envelope {
    pub(super) fn read(signal: Signal, head: &Parts) -> Result<Self, Protocol> {
        let is_grpc = head.uri.path() == signal.grpc_path();
        let protocol = Protocol::from_headers(&head.headers).filter(|protocol| (*protocol == Protocol::Grpc) == is_grpc);
        let is_compressed = match head.headers.get(if is_grpc { "grpc-encoding" } else { "content-encoding" }).map(HeaderValue::as_bytes) {
            None | Some(b"identity") => Some(false),
            Some(b"gzip") => Some(true),
            Some(_) => None,
        };
        let (protocol, is_compressed) = protocol.zip(is_compressed).ok_or(protocol.unwrap_or_default())?;
        Ok(Self { signal, protocol, is_compressed, provenance: Provenance::read(&head.headers) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn reply(signal: Signal, protocol: Protocol, outcome: Result<Acceptance, Refusal>) -> Response {
    let media = [(CONTENT_TYPE, protocol.content_type())];
    match outcome {
        Ok(Acceptance { store, rejected, message }) => {
            let partial_success = (rejected > 0 || message.is_some()).then(|| PartialSuccess { rejected: rejected.cast_signed(), error_message: message.unwrap_or_default() });
            let (store, message) = (store.map(|id| [(STORE_ID, id.to_string())]), response(signal, protocol, partial_success));
            let body = match protocol {
                Protocol::Grpc => Body::new(EncodeBody::new_server(GrpcBytesCodec, stream::iter([Ok::<_, Status>(message)]), None, SingleMessageCompressionOverride::Disable, None)),
                Protocol::HttpProtobuf | Protocol::HttpJson => message.into(),
            };
            (media, store, body).into_response()
        }
        Err(refusal) => {
            let (status, (_, code)) = (refusal.status(), refusal.codes());
            let refused = match protocol {
                Protocol::Grpc => status.into_http(),
                Protocol::HttpProtobuf => (code, media, status.details().to_vec()).into_response(),
                Protocol::HttpJson => {
                    let violation = refusal.problem().map(|problem| json!({ "@type": BadRequest::TYPE_URL, "fieldViolations": [{ "description": problem }] }));
                    (code, axum::Json(json!({ "code": i32::from(status.code()), "message": status.message(), "details": violation.as_slice() }))).into_response()
                }
            };
            ([("accept-encoding", "gzip"), ("grpc-accept-encoding", "gzip")], refused).into_response()
        }
    }
}

fn response(signal: Signal, protocol: Protocol, partial_success: Option<PartialSuccess>) -> Bytes {
    let rejected_records = match signal {
        Signal::Metrics => "rejectedDataPoints",
        Signal::Logs => "rejectedLogRecords",
        Signal::Traces => "rejectedSpans",
    };
    match (protocol, partial_success) {
        (Protocol::Grpc | Protocol::HttpProtobuf, partial_success) => ExportResponse { partial_success }.encode_to_vec().into(),
        (Protocol::HttpJson, None) => "{}".into(),
        (Protocol::HttpJson, Some(PartialSuccess { rejected, error_message })) =>
            json!({ "partialSuccess": { rejected_records: rejected.to_string(), "errorMessage": error_message } }).to_string().into(),
    }
}
