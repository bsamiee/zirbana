use core::{cmp::Reverse, error::Error, time::Duration};
use std::{borrow::Cow, io};

use backon::{ExponentialBuilder, Retryable};
use flate2::{Compression, bufread::GzEncoder};
use http_body_util::{BodyExt, Full, Limited};
use jiff::Timestamp;
use percent_encoding::percent_decode_str;
use prost::{Message, bytes::Bytes};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, RETRY_AFTER};
use reqwest::{Body, Client, Url};
use tokio::task::spawn_blocking;
use tokio::time::{Instant, timeout};
use tonic::codec::CompressionEncoding;
use tonic::{Code, Status};
use tonic_types::StatusExt;

use super::{DeliveryError, Disposition};
use crate::protocol::encoding::{excerpt, read, read_json};
use crate::protocol::exchange::store_id;
use crate::protocol::messages::{ExportResponse, PartialSuccess, decode_grpc_message};
use crate::signals::retry_delay;
use crate::{Acceptance, Batch, Payload, Protocol, Provenance};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Route {
    pub(super) client: Client,
    pub(super) endpoint: Url,
    pub(super) protocol: Protocol,
    pub(super) headers: HeaderMap,
    pub(super) timeout: Duration,
    pub(super) request_bytes: usize,
    pub(super) response_bytes: usize,
    pub(super) is_compressed: bool,
    pub(super) identify_batches: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

impl Route {
    pub(super) async fn deliver(&self, payload: &Payload) -> Result<Acceptance, DeliveryError> {
        let body = self.encode(payload).await?;
        let mut headers = self.headers.clone();
        Provenance { identity: payload.provenance.identity.filter(|_| self.identify_batches), ..payload.provenance }.write(&mut headers);
        let started = Instant::now();
        let attempts = (|| self.attempt(&headers, body.clone())).retry(ExponentialBuilder::default().with_jitter().without_max_times()).adjust(|failure, planned| match failure.disposition() {
            Disposition::Retryable { after } => planned.map(|delay| delay.max(after)).filter(|delay| started.elapsed().saturating_add(*delay) < self.timeout),
            Disposition::Refused | Disposition::Waiting => None,
        });
        timeout(self.timeout, attempts).await?
    }

    async fn encode(&self, Payload { signal, protobuf, .. }: &Payload) -> Result<Bytes, DeliveryError> {
        let (signal, protobuf, protocol, is_compressed, limit) = (*signal, protobuf.clone(), self.protocol, self.is_compressed, self.request_bytes);
        let encoding = spawn_blocking(move || -> Result<Bytes, DeliveryError> {
            let message = match protocol {
                Protocol::Grpc | Protocol::HttpProtobuf => protobuf,
                Protocol::HttpJson => Batch::decode(signal, Protocol::HttpProtobuf, &protobuf).map_err(io::Error::other)?.encode(protocol).map_err(io::Error::from)?.into(),
            };
            (message.len() <= limit).ok_or(DeliveryError::RequestSize { limit })?;
            let message = if is_compressed { read(GzEncoder::new(&*message, Compression::default()))?.into() } else { message };
            match protocol {
                Protocol::Grpc => {
                    let length = u32::try_from(message.len()).map_err(|_| DeliveryError::RequestSize { limit })?;
                    Ok([&[u8::from(is_compressed)][..], &length.to_be_bytes(), &message].concat().into())
                }
                Protocol::HttpProtobuf | Protocol::HttpJson => Ok(message),
            }
        });
        encoding.await.map_err(io::Error::from)?
    }

    async fn attempt(&self, request_headers: &HeaderMap, body: Bytes) -> Result<Acceptance, DeliveryError> {
        let answer = self.client.post(self.endpoint.clone()).headers(request_headers.clone()).body(body).send().await.map_err(reqwest::Error::without_url)?;
        let (status, headers, limit) = (answer.status(), answer.headers().clone(), self.response_bytes);
        let reply = Limited::new(Body::from(answer), limit).collect().await;
        if !status.is_success() {
            let message = reply.ok().and_then(|reply| refusal(&reply.to_bytes(), |text| self.diagnostic(text)));
            return Err(DeliveryError::Status { status, retry_after: headers.get(RETRY_AFTER).and_then(|value| retry_delay(value.to_str().ok()?, Timestamp::now())), message });
        }
        let reply = reply.map_err(|error| error.downcast::<reqwest::Error>().map_or(DeliveryError::ResponseSize { limit }, |error| error.without_url().into()))?;
        let ended = reply.trailers().into_iter().chain([&headers]).find_map(Status::from_header_map);
        let received = reply.to_bytes();
        let decoded = match (self.protocol, ended, Protocol::from_headers(&headers)) {
            (Protocol::Grpc, None, _) => Err(outside("the reply holds no gRPC status")),
            (Protocol::Grpc, Some(refused), _) if refused.code() != Code::Ok => Err(self.grpc_failure(&refused)),
            _ if received.is_empty() => Ok(ExportResponse::default()),
            (Protocol::Grpc, Some(_), _) => {
                let message = decode_grpc_message(Full::new(received), Some(CompressionEncoding::Gzip), limit).await.map_err(|refused| refused.map_or(DeliveryError::ResponseSize { limit }, outside));
                message.and_then(|message| Protocol::Grpc.decode(&message).map_err(outside))
            }
            (_, _, Some(stated @ (Protocol::HttpProtobuf | Protocol::HttpJson))) => stated.decode(&received).map_err(outside),
            (_, _, Some(Protocol::Grpc) | None) => Err(outside(format!("a reply of type {:?} to {}", headers.get(CONTENT_TYPE), self.protocol.content_type()))),
        };
        let accepted = decoded.and_then(|response| {
            let PartialSuccess { rejected, error_message } = response.partial_success.unwrap_or_default();
            Ok(Acceptance { store: store_id(&headers), rejected: u64::try_from(rejected).map_err(outside)?, message: self.diagnostic(&error_message) })
        });
        accepted.map_err(|error| match error {
            DeliveryError::Response(reason) => outside(self.diagnostic(&reason.to_string()).unwrap_or_default()),
            error => error,
        })
    }

    // --- [REFUSALS]

    fn grpc_failure(&self, status: &Status) -> DeliveryError {
        let code = status.code();
        let disposition = match (code, status.get_details_retry_info()) {
            (Code::ResourceExhausted, None) => Disposition::Refused,
            (Code::OutOfRange, _) if status.message().starts_with("Error, decoded message length too large:") => Disposition::Refused,
            (Code::Cancelled | Code::DeadlineExceeded | Code::Aborted | Code::OutOfRange | Code::Unavailable | Code::DataLoss | Code::ResourceExhausted, advice) =>
                Disposition::Retryable { after: advice.and_then(|details| details.retry_delay).unwrap_or_default() },
            _ => Disposition::Refused,
        };
        DeliveryError::Grpc { code, message: self.diagnostic(status.message()), disposition }
    }

    fn diagnostic(&self, text: &str) -> Option<String> {
        let headers = self
            .headers
            .iter()
            .filter(|(_, value)| value.is_sensitive())
            .filter_map(|(name, value)| {
                let value = str::from_utf8(value.as_bytes()).ok()?;
                let token = (name == AUTHORIZATION).then(|| value.split_once(' ').map(|(_, token)| token.trim())).flatten();
                Some([Some(value), token].into_iter().flatten().map(Cow::Borrowed))
            })
            .flatten();
        let credentials = self.endpoint.password().into_iter().chain([self.endpoint.username()]);
        let credentials = credentials.flat_map(|value| [Cow::Borrowed(value), percent_decode_str(value).decode_utf8_lossy()]);
        let query = self.endpoint.query_pairs().map(|(_, value)| value);
        let mut secrets = headers.chain(credentials).chain(query).filter(|value| !value.is_empty()).collect::<Vec<_>>();
        secrets.sort_unstable_by_key(|value| Reverse(value.len()));
        excerpt(&secrets.iter().fold(text.to_owned(), |text, secret| text.replace(&**secret, "[redacted]")))
    }
}

fn outside(source: impl Into<Box<dyn Error + Send + Sync>>) -> DeliveryError { DeliveryError::Response(source.into()) }

fn refusal(body: &[u8], diagnostic: impl Fn(&str) -> Option<String>) -> Option<String> {
    let json = || diagnostic(read_json::<serde_json::Value>(body).ok()?.get("message")?.as_str()?);
    let protobuf = || diagnostic(&tonic_types::Status::decode(body).ok()?.message);
    json().or_else(protobuf).or_else(|| diagnostic(str::from_utf8(body).ok()?))
}
