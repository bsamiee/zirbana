use core::{cmp::Reverse, error::Error, fmt, num::NonZero, time::Duration};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::{io, sync::Arc};

use backon::{ExponentialBuilder, Retryable};
use flate2::bufread::GzEncoder;
use futures::stream;
use http_body_util::{BodyExt, Full, Limited};
use jiff::Timestamp;
use percent_encoding::percent_decode_str;
use prost::{Message, bytes::Bytes};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};
use reqwest::{Body, Client, StatusCode, Url};
use serde::Serialize;
use tokio::time::{Instant, timeout};
use tonic::codec::{CompressionEncoding, EncodeBody};
use tonic::{Code, Status};
use tonic_types::StatusExt;

use self::configuration::Settings;
use crate::protocol::encoding::{excerpt, read, read_json};
use crate::protocol::messages::{ExportResponse, GrpcBytesCodec, PartialSuccess, decode_grpc_message};
use crate::signals::retry_delay;
#[cfg(feature = "storage")]
use crate::storage::StoreError;
use crate::{Batch, Protocol, Signal};

// --- [MODULES] -------------------------------------------------------------------------

mod configuration;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const BATCH_ID: HeaderName = HeaderName::from_static("otlp-batch-id");
pub(crate) const BATCH_TIME: HeaderName = HeaderName::from_static("otlp-batch-time");
pub(crate) const HISTORY_TIME: HeaderName = HeaderName::from_static("otlp-history-time");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Destinations {
    pub base: Option<Destination>,
    pub signals: BTreeMap<Signal, Destination>,
    pub headers: HeaderMap,
    pub timeout: Duration = Duration::from_secs(10),
    pub request_bytes: NonZero<usize> = const { NonZero::new(64 * 1024 * 1024).unwrap() },
    pub response_bytes: NonZero<usize> = const { NonZero::new(4 * 1024 * 1024).unwrap() },
    pub identify_batches: bool = false,
}

#[derive(Debug, Clone)]
pub struct Destination {
    pub endpoint: Url,
    pub protocol: Option<Protocol>,
}

impl From<Destination> for Destinations {
    fn from(base: Destination) -> Self { Self { base: Some(base), ..Self::default() } }
}

#[derive(Clone)]
pub struct OtlpExporter(Arc<[Route; 3]>);

impl fmt::Debug for OtlpExporter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_struct("OtlpExporter").finish_non_exhaustive() }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
pub enum Delivery {
    Accepted { warning: Option<String> },
    Rejected { records: u64, reason: String },
}

struct Route {
    client: Client,
    endpoint: Url,
    protocol: Protocol,
    headers: HeaderMap,
    timeout: Duration,
    request_bytes: usize,
    response_bytes: usize,
    is_compressed: bool,
    identify_batches: bool,
}

pub(crate) struct BatchReceipt<'batch> {
    pub(crate) identity: Option<&'batch str>,
    pub(crate) origin: Timestamp,
    pub(crate) history: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    Refused,
    Retryable { after: Duration },
    Waiting,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DeliveryError {
    #[error("invalid OTLP setting {name}")]
    Setting { name: String, source: Box<dyn Error + Send + Sync> },
    #[error("encode OTLP body")]
    Encode(#[from] io::Error),
    #[error("send OTLP")]
    Transport(#[from] reqwest::Error),
    #[error("OTLP receiver returned HTTP {status}{}", message.as_deref().map_or_else(String::new, |text| format!(": {text}")))]
    Status { status: StatusCode, retry_after: Option<Duration>, message: Option<String> },
    #[error("OTLP request exceeded {limit} bytes")]
    RequestSize { limit: usize },
    #[error("OTLP response exceeded {limit} bytes")]
    ResponseSize { limit: usize },
    #[error("OTLP receiver returned gRPC {code}{}", message.as_deref().map_or_else(String::new, |text| format!(": {text}")))]
    Grpc { code: Code, message: Option<String>, disposition: Disposition },
    #[error("OTLP export exceeded its deadline")]
    Deadline(#[from] tokio::time::error::Elapsed),
    #[error("OTLP receiver answered outside the protocol")]
    Response(#[source] Box<dyn Error + Send + Sync>),
    #[cfg(feature = "storage")]
    #[error("read or settle a delivery")]
    Store(#[from] StoreError),
}

impl DeliveryError {
    #[must_use]
    pub fn disposition(&self) -> Disposition {
        match self {
            Self::RequestSize { .. } | Self::ResponseSize { .. } | Self::Encode(_) => Disposition::Refused,
            Self::Transport(source) if !source.is_builder() => Disposition::Retryable { after: Duration::ZERO },
            Self::Setting { .. } | Self::Transport(_) | Self::Deadline(_) | Self::Response(_) => Disposition::Waiting,
            #[cfg(feature = "storage")]
            Self::Store(_) => Disposition::Waiting,
            Self::Status { status, retry_after, .. } => match *status {
                StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS | StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT =>
                    Disposition::Retryable { after: retry_after.unwrap_or_default() },
                _ => Disposition::Refused,
            },
            Self::Grpc { disposition, .. } => *disposition,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DELIVERY]

impl OtlpExporter {
    pub fn new(destinations: &Destinations, environment: impl IntoIterator<Item = (OsString, OsString)>) -> Result<Self, DeliveryError> {
        let settings = Settings::new(environment);
        let mut clients = HashMap::new();
        let mut route = |signal| Route::new(signal, destinations, &settings, &mut clients);
        Ok(Self(Arc::new([route(Signal::Metrics)?, route(Signal::Logs)?, route(Signal::Traces)?])))
    }

    pub async fn send(&self, batch: &Batch) -> Result<Delivery, DeliveryError> {
        if batch.is_empty() {
            return Ok(Delivery::Accepted { warning: None });
        }
        let route = self.route(batch.signal());
        route.export(batch.encode(route.protocol).map_err(io::Error::from)?.into(), None).await
    }

    #[cfg(feature = "storage")]
    pub(crate) async fn forward(&self, signal: Signal, protobuf: Bytes, receipt: BatchReceipt<'_>) -> Result<Delivery, DeliveryError> {
        let route = self.route(signal);
        let payload = match route.protocol {
            Protocol::Grpc | Protocol::HttpProtobuf => protobuf,
            Protocol::HttpJson => Batch::decode(signal, Protocol::HttpProtobuf, &protobuf).map_err(io::Error::other)?.encode(Protocol::HttpJson).map_err(io::Error::from)?.into(),
        };
        route.export(payload, Some(receipt)).await
    }

    pub fn endpoints(&self) -> impl Iterator<Item = &Url> { self.0.iter().map(|route| &route.endpoint) }

    #[cfg(feature = "storage")]
    pub(crate) fn timeout(&self, signal: Signal) -> Duration { self.route(signal).timeout }

    fn route(&self, signal: Signal) -> &Route {
        let [metrics, logs, traces] = &*self.0;
        match signal {
            Signal::Metrics => metrics,
            Signal::Logs => logs,
            Signal::Traces => traces,
        }
    }
}

// --- [REQUESTS]

impl Route {
    async fn export(&self, plain: Bytes, receipt: Option<BatchReceipt<'_>>) -> Result<Delivery, DeliveryError> {
        (plain.len() <= self.request_bytes).ok_or(DeliveryError::RequestSize { limit: self.request_bytes })?;
        let body = match self.protocol {
            Protocol::Grpc => {
                let message = stream::iter([Ok::<_, Status>(plain)]);
                let framed = EncodeBody::new_client(GrpcBytesCodec, message, self.is_compressed.then_some(CompressionEncoding::Gzip), None);
                framed.collect().await.map_err(io::Error::other)?.to_bytes()
            }
            Protocol::HttpProtobuf | Protocol::HttpJson if self.is_compressed => read(GzEncoder::new(&*plain, flate2::Compression::default()))?.into(),
            Protocol::HttpProtobuf | Protocol::HttpJson => plain,
        };
        let mut headers = self.headers.clone();
        if let Some(BatchReceipt { identity, origin, history }) = receipt {
            let identified = identity.filter(|_| self.identify_batches).map(HeaderValue::from_str).transpose().map_err(io::Error::other)?;
            let times = [(BATCH_TIME, identified.as_ref().map(|_| origin)), (HISTORY_TIME, history)];
            headers.extend(identified.map(|value| (BATCH_ID, value)));
            for (name, time) in times.into_iter().filter_map(|(name, time)| Some((name, time?))) {
                headers.insert(name, HeaderValue::try_from(time.as_nanosecond().to_string()).map_err(io::Error::other)?);
            }
        }
        let started = Instant::now();
        let attempts = (|| self.attempt(&headers, body.clone())).retry(ExponentialBuilder::default().with_jitter().without_max_times()).adjust(|failure, planned| match failure.disposition() {
            Disposition::Retryable { after } => planned.map(|delay| delay.max(after)).filter(|delay| started.elapsed().saturating_add(*delay) < self.timeout),
            Disposition::Refused | Disposition::Waiting => None,
        });
        let PartialSuccess { rejected, error_message } = timeout(self.timeout, attempts).await??;
        let reason = self.diagnostic(&error_message);
        Ok(match u64::try_from(rejected).map_err(outside)? {
            0 => Delivery::Accepted { warning: reason },
            records => Delivery::Rejected { records, reason: reason.unwrap_or_default() },
        })
    }

    async fn attempt(&self, request_headers: &HeaderMap, body: Bytes) -> Result<PartialSuccess, DeliveryError> {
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
        decoded.map(|response| response.partial_success.unwrap_or_default()).map_err(|error| match error {
            DeliveryError::Response(reason) => outside(self.diagnostic(&reason.to_string()).unwrap_or_default()),
            error => error,
        })
    }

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
        let query = self.endpoint.query_pairs().map(|(_, value)| value);
        let mut echoed =
            headers.chain(credentials.flat_map(|value| [Cow::Borrowed(value), percent_decode_str(value).decode_utf8_lossy()])).chain(query).filter(|value| !value.is_empty()).collect::<Vec<_>>();
        echoed.sort_unstable_by_key(|value| Reverse(value.len()));
        let text = echoed.into_iter().fold(Cow::Borrowed(text), |text, value| if text.contains(value.as_ref()) { Cow::Owned(text.replace(value.as_ref(), "[redacted]")) } else { text });
        excerpt(&text)
    }
}

fn outside(source: impl Into<Box<dyn Error + Send + Sync>>) -> DeliveryError { DeliveryError::Response(source.into()) }

fn refusal(body: &[u8], diagnostic: impl Fn(&str) -> Option<String>) -> Option<String> {
    let json = || diagnostic(read_json::<serde_json::Value>(body).ok()?.get("message")?.as_str()?);
    let protobuf = || diagnostic(&tonic_types::Status::decode(body).ok()?.message);
    json().or_else(protobuf).or_else(|| diagnostic(str::from_utf8(body).ok()?))
}
