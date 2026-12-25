use core::error::Error;
use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use core::{fmt, iter};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsStr, OsString};
use std::io;
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use flate2::bufread::GzEncoder;
use futures::stream;
use http_body_util::{BodyExt, Collected, Full};
use jiff::Timestamp;
use jiff::fmt::rfc2822::DateTimeParser;
use percent_encoding::{percent_decode_str, percent_encode};
use prost::Message;
use prost::bytes::Bytes;
use reqwest::header::{CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER, TE, USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::{Certificate, Client, ClientBuilder, Identity, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, PickFirst, serde_as};
use tokio::time::{Instant, timeout};
use tonic::codec::{CompressionEncoding, EncodeBody, Streaming};
use tonic::{Code, Status};
use tonic_types::StatusExt;

use crate::http::{EncodedMessage, read_body};
use crate::protocol::Protocol;
use crate::signals::{Batch, RESERVED, Signal, decode_json, read, read_json};
#[cfg(feature = "storage")]
use crate::storage::StoreError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Destinations {
    pub base: Option<Destination>,
    pub signals: BTreeMap<Signal, Destination>,
    pub headers: HeaderMap,
    pub timeout: Duration = Duration::from_secs(10),
    pub request_bytes: NonZero<usize> = const { NonZero::new(64 * 1024 * 1024).unwrap() },
    pub response_bytes: NonZero<usize> = const { NonZero::new(4 * 1024 * 1024).unwrap() },
}

#[derive(Debug, Clone)]
pub struct Destination {
    pub endpoint: Url,
    pub protocol: Option<Protocol>,
}

impl From<Destination> for Destinations {
    fn from(base: Destination) -> Self { Self { base: Some(base), ..Self::default() } }
}

impl Destinations {
    pub fn variables(&self) -> impl Iterator<Item = (&'static str, String)> {
        let headers = self.headers.iter().map(|(name, value)| format!("{name}={}", percent_encode(value.as_bytes(), RESERVED))).collect::<Vec<_>>().join(",");
        self.addresses().chain((!headers.is_empty()).then_some(("OTEL_EXPORTER_OTLP_HEADERS", headers)))
    }

    fn addresses(&self) -> impl Iterator<Item = (&'static str, String)> {
        let base = self.base.iter().flat_map(|base| [("OTEL_EXPORTER_OTLP_ENDPOINT", base.endpoint.to_string()), ("OTEL_EXPORTER_OTLP_PROTOCOL", base.protocol.unwrap_or_default().to_string())]);
        base.chain(self.signals.iter().flat_map(|(signal, target)| {
            let [endpoint, protocol] = match signal {
                Signal::Metrics => ["OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", "OTEL_EXPORTER_OTLP_METRICS_PROTOCOL"],
                Signal::Logs => ["OTEL_EXPORTER_OTLP_LOGS_ENDPOINT", "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL"],
                Signal::Traces => ["OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", "OTEL_EXPORTER_OTLP_TRACES_PROTOCOL"],
            };
            iter::once((endpoint, target.endpoint.to_string())).chain(target.protocol.map(|stated| (protocol, stated.to_string())))
        }))
    }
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
}

struct Settings<'stated> {
    signal: Signal,
    variables: &'stated HashMap<OsString, OsString>,
}

#[derive(PartialEq, Message, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Reply {
    #[prost(message, optional, tag = "1")]
    partial_success: Option<Receipt>,
}

#[serde_as]
#[derive(PartialEq, Message, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Receipt {
    #[prost(int64, tag = "1")]
    #[serde_as(as = "PickFirst<(_, DisplayFromStr)>")]
    #[serde(rename = "rejectedDataPoints", alias = "rejectedLogRecords", alias = "rejectedSpans")]
    rejected: i64,
    #[prost(string, tag = "2")]
    error_message: String,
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
    #[error("OTLP receiver returned gRPC status")]
    Grpc(#[from] Status),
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
                StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNPROCESSABLE_ENTITY | StatusCode::INTERNAL_SERVER_ERROR => Disposition::Refused,
                StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS | StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT =>
                    Disposition::Retryable { after: retry_after.unwrap_or_default() },
                _ => Disposition::Waiting,
            },
            Self::Grpc(status) => match (status.code(), status.get_details_retry_info()) {
                (Code::InvalidArgument | Code::AlreadyExists | Code::FailedPrecondition | Code::Internal | Code::Unknown, _) | (Code::ResourceExhausted, None) => Disposition::Refused,
                (Code::OutOfRange, _) if status.message().starts_with("Error, decoded message length too large:") => Disposition::Refused,
                (Code::Cancelled | Code::DeadlineExceeded | Code::Aborted | Code::OutOfRange | Code::Unavailable | Code::DataLoss | Code::ResourceExhausted, advice) =>
                    Disposition::Retryable { after: advice.and_then(|details| details.retry_delay).unwrap_or_default() },
                _ => Disposition::Waiting,
            },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl OtlpExporter {
    pub fn new(destinations: &Destinations, variables: impl IntoIterator<Item = (OsString, OsString)>) -> Result<Self, DeliveryError> {
        let is_replaced = |name: &OsStr| destinations.base.is_some() && name.to_str().is_some_and(|text| text.ends_with("_ENDPOINT") || text.ends_with("_PROTOCOL"));
        let declared = destinations.addresses().map(|(name, value)| (name.into(), value.into()));
        let variables = variables.into_iter().filter(|(name, value)| !value.is_empty() && !is_replaced(name)).chain(declared).collect::<HashMap<_, _>>();
        let mut clients = HashMap::<_, Client>::new();
        let mut route = |signal| -> Result<Route, DeliveryError> {
            let settings = Settings { signal, variables: &variables };
            let (protocol, endpoint) = settings.address()?;
            let files = ["CERTIFICATE", "CLIENT_CERTIFICATE", "CLIENT_KEY"].map(|key| settings.variable(key).1);
            let client = match clients.entry((protocol == Protocol::Grpc, endpoint.origin(), files)) {
                Entry::Occupied(shared) => shared.get().clone(),
                Entry::Vacant(missing) => missing.insert(settings.client(protocol, &endpoint)?).clone(),
            };
            let is_compressed = settings.read("COMPRESSION", |text| match text.map(str::to_ascii_lowercase).as_deref() {
                None | Some("none") => Ok(false),
                Some("gzip") => Ok(true),
                Some(other) => Err(unsupported(other)),
            })?;
            let timeout = settings.read("TIMEOUT", |text| Ok(text.map_or(Ok(destinations.timeout), |millis| millis.parse::<u64>().map(Duration::from_millis))?))?;
            let mut headers = HeaderMap::from_iter([(USER_AGENT, HeaderValue::from_static(concat!(env!("CARGO_PKG_NAME"), "-rust/", env!("CARGO_PKG_VERSION"))))]);
            headers.extend(destinations.headers.clone());
            headers.extend(settings.read("HEADERS", |text| header_list(text.unwrap_or_default()))?);
            headers.insert(CONTENT_TYPE, HeaderValue::from_static(protocol.content_type()));
            let encoding = if protocol == Protocol::Grpc {
                headers.insert(TE, HeaderValue::from_static("trailers"));
                headers.insert("grpc-accept-encoding", HeaderValue::from_static("gzip"));
                HeaderName::from_static("grpc-encoding")
            } else {
                CONTENT_ENCODING
            };
            headers.extend(is_compressed.then(|| (encoding, HeaderValue::from_static("gzip"))));
            Ok(Route {
                client,
                endpoint,
                protocol,
                headers,
                timeout: if timeout.is_zero() { Duration::MAX } else { timeout },
                request_bytes: destinations.request_bytes.get(),
                response_bytes: destinations.response_bytes.get(),
                is_compressed,
            })
        };
        Ok(Self(Arc::new([route(Signal::Metrics)?, route(Signal::Logs)?, route(Signal::Traces)?])))
    }

    pub async fn send(&self, batch: &Batch) -> Result<Delivery, DeliveryError> {
        if batch.is_empty() {
            return Ok(Delivery::Accepted { warning: None });
        }
        let route = self.route(batch.signal());
        route.export(batch.encode(route.protocol).map_err(io::Error::from)?.into()).await
    }

    pub async fn forward(&self, signal: Signal, protobuf: Bytes) -> Result<Delivery, DeliveryError> {
        let route = self.route(signal);
        match route.protocol {
            Protocol::Grpc | Protocol::HttpProtobuf => route.export(protobuf).await,
            Protocol::HttpJson => self.send(&Batch::decode(signal, Protocol::HttpProtobuf, &protobuf).map_err(io::Error::other)?).await,
        }
    }

    pub fn endpoints(&self) -> impl Iterator<Item = &Url> { self.0.iter().map(|route| &route.endpoint) }

    fn route(&self, signal: Signal) -> &Route {
        let [metrics, logs, traces] = &*self.0;
        match signal {
            Signal::Metrics => metrics,
            Signal::Logs => logs,
            Signal::Traces => traces,
        }
    }
}

// --- [SETTINGS]

impl<'stated> Settings<'stated> {
    fn variable(&self, key: &str) -> (String, Option<&'stated OsString>) {
        let own = format!("OTEL_EXPORTER_OTLP_{}_{key}", self.signal.to_string().to_ascii_uppercase());
        let name = if self.variables.contains_key(OsStr::new(&own)) { own } else { format!("OTEL_EXPORTER_OTLP_{key}") };
        let value = self.variables.get(OsStr::new(&name));
        (name, value)
    }

    fn read<T>(&self, key: &str, parse: impl FnOnce(Option<&str>) -> Result<T, Box<dyn Error + Send + Sync>>) -> Result<T, DeliveryError> {
        let (name, value) = self.variable(key);
        let text = value.map(|held| held.to_str().ok_or("the value is not Unicode")).transpose();
        text.map_err(Into::into).and_then(parse).map_err(|source| DeliveryError::Setting { name, source })
    }

    fn address(&self) -> Result<(Protocol, Url), DeliveryError> {
        let protocol = self.read("PROTOCOL", |stated| stated.map_or(Ok(Protocol::default()), |text| text.parse::<Protocol>().map_err(|_| unsupported(text))))?;
        let is_insecure = self.read("INSECURE", |stated| Ok(stated.is_some_and(|text| text.eq_ignore_ascii_case("true"))))?;
        let is_shared = self.variable("ENDPOINT").0 == "OTEL_EXPORTER_OTLP_ENDPOINT";
        let (standard, scheme, path) = match protocol {
            Protocol::Grpc => ("http://localhost:4317", if is_insecure { "http://" } else { "https://" }, Some(self.signal.grpc_path().to_owned())),
            Protocol::HttpProtobuf | Protocol::HttpJson => ("http://localhost:4318", "", is_shared.then(|| format!("/v1/{}", self.signal))),
        };
        let endpoint = self.read("ENDPOINT", |stated| {
            let text = stated.unwrap_or(standard);
            let mut endpoint = if text.contains("://") { text.parse::<Url>() } else { format!("{scheme}{text}").parse() }?;
            matches!(endpoint.scheme(), "http" | "https").ok_or_else(|| unsupported(endpoint.as_str()))?;
            if let Some(path) = path {
                endpoint.set_path(&format!("{}{path}", endpoint.path().trim_end_matches('/')));
            }
            Ok(endpoint)
        })?;
        Ok((protocol, endpoint))
    }

    fn client(&self, protocol: Protocol, endpoint: &Url) -> Result<Client, DeliveryError> {
        let authority = self.read("CERTIFICATE", |stated| match stated.map(fs_err::read).transpose()? {
            None => Ok(Vec::new()),
            Some(pem) => Some(Certificate::from_pem_bundle(&pem)?).filter(|held| !held.is_empty()).ok_or_else(|| "the file holds no certificate".into()),
        })?;
        let key = self.read("CLIENT_KEY", |stated| Ok(stated.map(fs_err::read).transpose()?))?;
        let identity = self.read("CLIENT_CERTIFICATE", |stated| match (stated, key) {
            (None, None) => Ok(None),
            (Some(certificate), Some(key)) => Ok(Some(Identity::from_pem(&[fs_err::read(certificate)?, key].join(&b'\n'))?)),
            (Some(_), None) | (None, Some(_)) => Err("a client certificate and its key are stated together".into()),
        })?;
        let is_near = is_loopback(endpoint);
        let client = || {
            let client = identity.iter().cloned().fold(Client::builder().redirect(Policy::none()), ClientBuilder::identity);
            let client = if protocol == Protocol::Grpc { client.http2_prior_knowledge() } else { client };
            if is_near { client.no_proxy() } else { client }
        };
        let trusting = || client().tls_certs_merge(authority.iter().cloned()).build();
        Ok(match (is_near, endpoint.scheme()) {
            (true, "http") => client().tls_certs_only([]).build(),
            (false, "http") => trusting().or_else(|_| client().tls_certs_only(authority.iter().cloned()).build()),
            _ => trusting(),
        }?)
    }
}

pub(crate) fn is_loopback(endpoint: &Url) -> bool {
    endpoint.host_str().is_some_and(|host| host == "localhost" || host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok_and(|address| address.is_loopback()))
}

fn unsupported(text: &str) -> Box<dyn Error + Send + Sync> { format!("unsupported value {text}").into() }

fn header_list(text: &str) -> Result<HeaderMap, Box<dyn Error + Send + Sync>> {
    let header = |(key, value): (&str, &str)| {
        let mut value = HeaderValue::try_from(percent_decode_str(value.trim()).collect::<Vec<_>>()).ok()?;
        value.set_sensitive(true);
        Some((key.trim().parse::<HeaderName>().ok()?, value))
    };
    let pairs = text.split(',').filter(|pair| !pair.trim().is_empty());
    pairs.map(|pair| pair.split_once('=').and_then(header).ok_or_else(|| unsupported(pair.split('=').next().unwrap_or(pair)))).collect()
}

// --- [REQUESTS]

impl Route {
    async fn export(&self, plain: Bytes) -> Result<Delivery, DeliveryError> {
        let body = self.body(plain).await?;
        let started = Instant::now();
        let attempts = (|| self.attempt(body.clone())).retry(ExponentialBuilder::default().with_jitter().without_max_times()).adjust(|failure, planned| match failure.disposition() {
            Disposition::Retryable { after } => planned.map(|delay| delay.max(after)).filter(|delay| started.elapsed().saturating_add(*delay) < self.timeout),
            Disposition::Refused | Disposition::Waiting => None,
        });
        let Receipt { rejected, error_message } = timeout(self.timeout, attempts).await??;
        let reason = excerpt(&error_message);
        Ok(match u64::try_from(rejected) {
            Ok(records @ 1..) => Delivery::Rejected { records, reason: reason.unwrap_or_default() },
            Ok(0) | Err(_) => Delivery::Accepted { warning: reason },
        })
    }

    async fn body(&self, plain: Bytes) -> Result<Bytes, DeliveryError> {
        (plain.len() <= self.request_bytes).ok_or(DeliveryError::RequestSize { limit: self.request_bytes })?;
        match self.protocol {
            Protocol::Grpc => {
                let message = stream::iter([Ok::<_, Status>(plain)]);
                let framed = EncodeBody::new_client(EncodedMessage, message, self.is_compressed.then_some(CompressionEncoding::Gzip), None);
                Ok(framed.collect().await.map_err(io::Error::other)?.to_bytes())
            }
            Protocol::HttpProtobuf | Protocol::HttpJson if self.is_compressed => Ok(read(GzEncoder::new(&*plain, flate2::Compression::default()))?.into()),
            Protocol::HttpProtobuf | Protocol::HttpJson => Ok(plain),
        }
    }

    async fn attempt(&self, body: Bytes) -> Result<Receipt, DeliveryError> {
        let answer = self.client.post(self.endpoint.clone()).headers(self.headers.clone()).body(body).send().await.map_err(reqwest::Error::without_url)?;
        let (status, headers) = (answer.status(), answer.headers().clone());
        match (status.is_success(), read_body(answer, self.response_bytes).await) {
            (true, Ok(Some(reply))) => self.receipt(&headers, reply).await,
            (true, Ok(None)) => Err(DeliveryError::ResponseSize { limit: self.response_bytes }),
            (true, Err(error)) => Err(error.into()),
            (false, reply) =>
                Err(DeliveryError::Status { status, retry_after: headers.get(RETRY_AFTER).and_then(retry_delay), message: reply.ok().flatten().and_then(|reply| refusal(&reply.to_bytes())) }),
        }
    }

    async fn receipt(&self, headers: &HeaderMap, collected: Collected<Bytes>) -> Result<Receipt, DeliveryError> {
        let ended = collected.trailers().into_iter().chain([headers]).find_map(Status::from_header_map);
        let (media, body) = (headers.get(CONTENT_TYPE), collected.to_bytes());
        let encoding = media.and_then(|media| Protocol::from_content_type(media.to_str().ok()?));
        let reply = match (self.protocol, ended, encoding) {
            (Protocol::Grpc, None, _) => Err(outside("the reply holds no gRPC status")),
            (Protocol::Grpc, Some(status), _) if status.code() != Code::Ok => Err(status.into()),
            _ if body.is_empty() => Ok(Reply::default()),
            (Protocol::Grpc, Some(_), _) => self.unframed(body).await.and_then(|message| Reply::decode(message).map_err(outside)),
            (_, _, Some(Protocol::HttpProtobuf)) => Reply::decode(body).map_err(outside),
            (_, _, Some(Protocol::HttpJson)) => decode_json(&body).map_err(outside),
            (_, _, Some(Protocol::Grpc) | None) => Err(outside(format!("a reply of type {media:?} to {}", self.protocol.content_type()))),
        };
        Ok(reply?.partial_success.unwrap_or_default())
    }

    async fn unframed(&self, body: Bytes) -> Result<Bytes, DeliveryError> {
        let mut messages = Streaming::new_response(EncodedMessage, Full::new(body), StatusCode::OK, Some(CompressionEncoding::Gzip), Some(self.response_bytes));
        messages.message().await.map(Option::unwrap_or_default).map_err(|status| match status.code() {
            Code::OutOfRange | Code::ResourceExhausted => DeliveryError::ResponseSize { limit: self.response_bytes },
            _ => outside(status),
        })
    }
}

fn outside(source: impl Into<Box<dyn Error + Send + Sync>>) -> DeliveryError { DeliveryError::Response(source.into()) }

fn retry_delay(value: &HeaderValue) -> Option<Duration> {
    let text = value.to_str().ok()?.trim();
    text.parse().ok().map(Duration::from_secs).or_else(|| DateTimeParser::new().parse_timestamp(text).ok()?.duration_since(Timestamp::now()).try_into().ok())
}

fn refusal(body: &[u8]) -> Option<String> {
    let json = || excerpt(read_json::<serde_json::Value>(body).ok()?.get("message")?.as_str()?);
    let protobuf = || excerpt(&tonic_types::Status::decode(body).ok()?.message);
    json().or_else(protobuf).or_else(|| excerpt(str::from_utf8(body).ok()?))
}

fn excerpt(text: &str) -> Option<String> {
    let text = text.trim();
    let (kept, _) = text.split_at(text.floor_char_boundary(4096));
    (!kept.is_empty()).then(|| kept.to_owned())
}
