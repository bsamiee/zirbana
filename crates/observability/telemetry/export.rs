use core::error::Error;
use core::fmt;
use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsStr, OsString};
use std::io;
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use flate2::bufread::GzEncoder;
use futures::{StreamExt, TryStreamExt, stream};
use http_body_util::{BodyExt, Full, Limited};
use jiff::Timestamp;
use jiff::fmt::rfc2822::DateTimeParser;
use percent_encoding::{percent_decode_str, percent_encode};
use prost::Message;
use prost::bytes::{Buf, BufMut, Bytes};
use reqwest::header::{CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER, TE, USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::{Body, Certificate, Client, ClientBuilder, Identity, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, PickFirst, serde_as};
use strum::VariantArray;
use tokio::time::{Instant, timeout};
use tonic::codec::{CompressionEncoding, DecodeBuf, Decoder, EncodeBody, EncodeBuf, Encoder, Streaming};
use tonic::{Code, Status};
use tonic_types::StatusExt;

use crate::Protocol;
use crate::signals::{Batch, RESERVED, Signal, excerpt, read, read_json};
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
    pub fn variables(&self) -> impl Iterator<Item = (String, String)> {
        let headers = self.headers.iter().map(|(name, value)| format!("{name}={}", percent_encode(value.as_bytes(), RESERVED))).collect::<Vec<_>>().join(",");
        self.addresses().chain((!headers.is_empty()).then(|| (variable(None, "HEADERS"), headers)))
    }

    fn addresses(&self) -> impl Iterator<Item = (String, String)> {
        let base = self.base.iter().map(|base| (None, &base.endpoint, Some(base.protocol.unwrap_or_default())));
        let targets = base.chain(self.signals.iter().map(|(&signal, target)| (Some(signal), &target.endpoint, target.protocol)));
        let stated = targets.flat_map(|(signal, endpoint, protocol)| [(signal, "ENDPOINT", Some(endpoint.to_string())), (signal, "PROTOCOL", protocol.map(|held| held.to_string()))]);
        stated.filter_map(|(signal, key, value)| Some((variable(signal, key), value?)))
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
pub(crate) struct Reply {
    #[prost(message, optional, tag = "1")]
    pub(crate) partial_success: Option<Receipt>,
}

#[serde_as]
#[derive(PartialEq, Message, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Receipt {
    #[prost(int64, tag = "1")]
    #[serde_as(as = "PickFirst<(_, DisplayFromStr)>")]
    #[serde(rename = "rejectedDataPoints", alias = "rejectedLogRecords", alias = "rejectedSpans")]
    pub(crate) rejected: i64,
    #[prost(string, tag = "2")]
    pub(crate) error_message: String,
}

pub(crate) struct EncodedMessage;

impl Encoder for EncodedMessage {
    type Error = Status;
    type Item = Bytes;

    fn encode(&mut self, message: Bytes, frame: &mut EncodeBuf<'_>) -> Result<(), Status> {
        frame.put(message);
        Ok(())
    }
}

impl Decoder for EncodedMessage {
    type Error = Status;
    type Item = Bytes;

    fn decode(&mut self, message: &mut DecodeBuf<'_>) -> Result<Option<Bytes>, Status> { Ok(Some(message.copy_to_bytes(message.remaining()))) }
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
        let own = variable(Some(self.signal), key);
        let name = if self.variables.contains_key(OsStr::new(&own)) { own } else { variable(None, key) };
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
        let is_shared = self.variable("ENDPOINT").0 == variable(None, "ENDPOINT");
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

fn variable(signal: Option<Signal>, key: &str) -> String {
    let scope = signal.map_or_default(|signal| format!("{signal}_").to_ascii_uppercase());
    format!("OTEL_EXPORTER_OTLP_{scope}{key}")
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
        (plain.len() <= self.request_bytes).ok_or(DeliveryError::RequestSize { limit: self.request_bytes })?;
        let body = match self.protocol {
            Protocol::Grpc => {
                let message = stream::iter([Ok::<_, Status>(plain)]);
                let framed = EncodeBody::new_client(EncodedMessage, message, self.is_compressed.then_some(CompressionEncoding::Gzip), None);
                framed.collect().await.map_err(io::Error::other)?.to_bytes()
            }
            Protocol::HttpProtobuf | Protocol::HttpJson if self.is_compressed => read(GzEncoder::new(&*plain, flate2::Compression::default()))?.into(),
            Protocol::HttpProtobuf | Protocol::HttpJson => plain,
        };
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

    async fn attempt(&self, body: Bytes) -> Result<Receipt, DeliveryError> {
        let answer = self.client.post(self.endpoint.clone()).headers(self.headers.clone()).body(body).send().await.map_err(reqwest::Error::without_url)?;
        let (status, headers, limit) = (answer.status(), answer.headers().clone(), self.response_bytes);
        let reply = Limited::new(Body::from(answer), limit).collect().await;
        if !status.is_success() {
            let message = reply.ok().and_then(|reply| refusal(&reply.to_bytes()));
            return Err(DeliveryError::Status { status, retry_after: headers.get(RETRY_AFTER).and_then(retry_delay), message });
        }
        let reply = reply.map_err(|error| error.downcast::<reqwest::Error>().map_or(DeliveryError::ResponseSize { limit }, |error| error.without_url().into()))?;
        let ended = reply.trailers().into_iter().chain([&headers]).find_map(Status::from_header_map);
        let received = reply.to_bytes();
        let decoded = match (self.protocol, ended, Protocol::from_headers(&headers)) {
            (Protocol::Grpc, None, _) => Err(outside("the reply holds no gRPC status")),
            (Protocol::Grpc, Some(refused), _) if refused.code() != Code::Ok => Err(refused.into()),
            _ if received.is_empty() => Ok(Reply::default()),
            (Protocol::Grpc, Some(_), _) => {
                let message = unframed(Full::new(received), Some(CompressionEncoding::Gzip), limit).await.map_err(|refused| refused.map_or(DeliveryError::ResponseSize { limit }, outside));
                message.and_then(|message| Protocol::Grpc.decode(&message).map_err(outside))
            }
            (_, _, Some(stated @ (Protocol::HttpProtobuf | Protocol::HttpJson))) => stated.decode(&received).map_err(outside),
            (_, _, Some(Protocol::Grpc) | None) => Err(outside(format!("a reply of type {:?} to {}", headers.get(CONTENT_TYPE), self.protocol.content_type()))),
        };
        Ok(decoded?.partial_success.unwrap_or_default())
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

// --- [MESSAGES]

impl Protocol {
    pub(crate) const fn content_type(self) -> &'static str {
        match self {
            Self::Grpc => "application/grpc",
            Self::HttpProtobuf => "application/x-protobuf",
            Self::HttpJson => "application/json",
        }
    }

    pub(crate) fn from_headers(headers: &HeaderMap) -> Option<Self> {
        let media = headers.get(CONTENT_TYPE)?.to_str().ok()?.split([';', '+']).next()?.trim();
        Self::VARIANTS.iter().copied().find(|protocol| media.eq_ignore_ascii_case(protocol.content_type()))
    }
}

pub(crate) async fn unframed(body: impl BodyExt<Error: Into<Box<dyn Error + Send + Sync>>> + Send + 'static, coding: Option<CompressionEncoding>, limit: usize) -> Result<Bytes, Option<Status>> {
    let messages = Streaming::new_request(EncodedMessage, body, coding, Some(limit)).take(2).try_collect::<Vec<_>>().await;
    let messages = messages.map_err(|status| (!matches!(status.code(), Code::OutOfRange | Code::ResourceExhausted)).then_some(status))?;
    <[Bytes; 1]>::try_from(messages).map(|[message]| message).map_err(|_| Some(Status::invalid_argument("Expected one message")))
}
