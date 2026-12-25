use core::error::Error;
use core::fmt;
use core::num::NonZero;
use core::time::Duration;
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
use percent_encoding::percent_decode_str;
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

use crate::http::{EncodedMessage, is_local, read_body};
use crate::signals::{Batch, Protocol, Signal, decode_json, read};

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
        let shared = self.base.as_ref().and_then(|base| base.protocol).unwrap_or_default();
        let base = [("OTEL_EXPORTER_OTLP_ENDPOINT", self.base.as_ref().map(|base| base.endpoint.to_string())), ("OTEL_EXPORTER_OTLP_PROTOCOL", Some(shared.to_string()))];
        let signals = self.signals.iter().flat_map(|(signal, target)| {
            let names = match signal {
                Signal::Metrics => ["OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", "OTEL_EXPORTER_OTLP_METRICS_PROTOCOL"],
                Signal::Logs => ["OTEL_EXPORTER_OTLP_LOGS_ENDPOINT", "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL"],
                Signal::Traces => ["OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", "OTEL_EXPORTER_OTLP_TRACES_PROTOCOL"],
            };
            names.into_iter().zip([Some(target.endpoint.to_string()), target.protocol.map(|value| value.to_string())])
        });
        base.into_iter().chain(signals).filter_map(|(name, value)| Some((name, value?)))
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

struct Environment<'stated> {
    signal: Signal,
    variables: &'stated HashMap<String, OsString>,
}

#[derive(PartialEq, Eq, Hash)]
struct Setting<'stated> {
    name: String,
    value: &'stated OsStr,
}

#[derive(PartialEq, Eq, Hash)]
struct Connection<'stated> {
    is_grpc: bool,
    is_secure: bool,
    is_local: bool,
    authority: Option<Setting<'stated>>,
    certificate: Option<Setting<'stated>>,
    key: Option<Setting<'stated>>,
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

#[derive(Debug, thiserror::Error)]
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
}

impl DeliveryError {
    #[must_use]
    pub fn refuses_batch(&self) -> bool {
        match self {
            Self::Status { status, .. } => matches!(*status, StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNPROCESSABLE_ENTITY | StatusCode::INTERNAL_SERVER_ERROR),
            Self::Grpc(status) => match status.code() {
                Code::InvalidArgument | Code::AlreadyExists | Code::FailedPrecondition | Code::Internal | Code::Unknown => true,
                Code::ResourceExhausted | Code::OutOfRange => self.retry_after().is_none(),
                _ => false,
            },
            Self::RequestSize { .. } | Self::ResponseSize { .. } | Self::Encode(_) => true,
            Self::Setting { .. } | Self::Transport(_) | Self::Deadline(_) | Self::Response(_) => false,
        }
    }

    fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Status {
                status: StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS | StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT,
                retry_after,
                ..
            } => Some(retry_after.unwrap_or_default()),
            Self::Grpc(status) => {
                let delay = status.get_details_retry_info().map(|details| details.retry_delay.unwrap_or_default());
                match status.code() {
                    Code::ResourceExhausted => delay,
                    Code::OutOfRange if status.message().starts_with("Error, decoded message length too large:") => None,
                    Code::Cancelled | Code::DeadlineExceeded | Code::Aborted | Code::OutOfRange | Code::Unavailable | Code::DataLoss => Some(delay.unwrap_or_default()),
                    _ => None,
                }
            }
            Self::Transport(source) => (!source.is_builder()).then_some(Duration::ZERO),
            _ => None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl OtlpExporter {
    pub fn new(destinations: &Destinations, variables: impl IntoIterator<Item = (OsString, OsString)>) -> Result<Self, DeliveryError> {
        let named = |(name, value): (OsString, OsString)| Some((name.into_string().ok()?, value)).filter(|(name, value)| name.starts_with("OTEL_EXPORTER_OTLP_") && !value.is_empty());
        let variables = variables.into_iter().filter_map(named).collect::<HashMap<_, _>>();
        let mut clients = HashMap::new();
        let mut route = |signal| Route::resolve(destinations, &Environment { signal, variables: &variables }, &mut clients);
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

impl Setting<'_> {
    fn read<T>(&self, parse: impl FnOnce(&str) -> Result<T, Box<dyn Error + Send + Sync>>) -> Result<T, DeliveryError> {
        self.value.to_str().ok_or_else(|| unsupported(&self.value.display().to_string())).and_then(parse).map_err(|source| self.refused(source))
    }

    fn refused(&self, source: impl Into<Box<dyn Error + Send + Sync>>) -> DeliveryError { DeliveryError::Setting { name: self.name.clone(), source: source.into() } }
}

impl<'stated> Environment<'stated> {
    fn stated(&self, key: &str) -> Option<Setting<'stated>> {
        let names = [scoped(self.signal, key), format!("OTEL_EXPORTER_OTLP_{key}")];
        names.into_iter().find_map(|name| self.variables.get(&name).map(|value| Setting { name, value: value.as_os_str() }))
    }

    fn read<T>(&self, key: &str, parse: impl FnOnce(&str) -> Result<T, Box<dyn Error + Send + Sync>>) -> Result<Option<T>, DeliveryError> {
        self.stated(key).map(|setting| setting.read(parse)).transpose()
    }

    fn collector(&self) -> Result<(Protocol, Url, bool), DeliveryError> {
        let protocol = self.read("PROTOCOL", |text| text.parse::<Protocol>().map_err(|_| unsupported(text)))?.unwrap_or_default();
        let is_insecure = self.read("INSECURE", |text| Ok(text.eq_ignore_ascii_case("true")))?.unwrap_or_default();
        let (standard, scheme) = match protocol {
            Protocol::Grpc => ("http://localhost:4317", if is_insecure { "http://" } else { "https://" }),
            Protocol::HttpProtobuf | Protocol::HttpJson => ("http://localhost:4318", ""),
        };
        let stated = self.stated("ENDPOINT").unwrap_or_else(|| Setting { name: String::new(), value: OsStr::new(standard) });
        let endpoint = stated.read(|text| {
            let scheme = if text.contains("://") { "" } else { scheme };
            Ok(format!("{scheme}{text}").parse::<Url>()?)
        })?;
        Ok((protocol, endpoint, stated.name == scoped(self.signal, "ENDPOINT")))
    }

    fn target(&self, destinations: &Destinations) -> Result<(Protocol, Url), DeliveryError> {
        let (own, base) = (destinations.signals.get(&self.signal), destinations.base.as_ref());
        let (protocol, mut endpoint, is_own) = match own.or(base) {
            Some(target) => (target.protocol.or_else(|| base?.protocol).unwrap_or_default(), target.endpoint.clone(), own.is_some()),
            None => self.collector()?,
        };
        matches!(endpoint.scheme(), "http" | "https").ok_or_else(|| DeliveryError::Setting { name: scoped(self.signal, "ENDPOINT"), source: unsupported(endpoint.as_str()) })?;
        let path = match protocol {
            Protocol::Grpc => Some(self.signal.grpc_path().to_owned()),
            Protocol::HttpProtobuf | Protocol::HttpJson => (!is_own).then(|| format!("/v1/{}", self.signal)),
        };
        if let Some(path) = path.map(|path| format!("{}{path}", endpoint.path().trim_end_matches('/'))) {
            endpoint.set_path(&path);
        }
        Ok((protocol, endpoint))
    }
}

impl Connection<'_> {
    fn client(&self) -> Result<Client, DeliveryError> {
        let file = |setting: &Setting<'_>| setting.read(|path| Ok(fs_err::read(path)?));
        let authority = self.authority.as_ref().map(|stated| Certificate::from_pem_bundle(&file(stated)?).map_err(|source| stated.refused(source))).transpose()?.unwrap_or_default();
        let identity = match (&self.certificate, &self.key) {
            (None, None) => None,
            (Some(certificate), Some(key)) => Some(Identity::from_pem(&[file(certificate)?, file(key)?].join(&b'\n')).map_err(|source| certificate.refused(source))?),
            (Some(alone), None) | (None, Some(alone)) => return Err(alone.refused("a client certificate and its key are stated together")),
        };
        let client = identity.into_iter().fold(Client::builder().redirect(Policy::none()), ClientBuilder::identity);
        let client = if self.is_grpc { client.http2_prior_knowledge() } else { client };
        let client = match (self.is_local, self.is_secure) {
            (true, false) => client.no_proxy().tls_certs_only([]),
            (true, true) => client.no_proxy().tls_certs_merge(authority),
            (false, _) => client.tls_certs_merge(authority),
        };
        Ok(client.build()?)
    }
}

impl Route {
    fn resolve<'stated>(destinations: &Destinations, environment: &Environment<'stated>, clients: &mut HashMap<Connection<'stated>, Client>) -> Result<Self, DeliveryError> {
        let (protocol, endpoint) = environment.target(destinations)?;
        let is_compressed = environment.read("COMPRESSION", |text| match text.to_ascii_lowercase().as_str() {
            "none" => Ok(false),
            "gzip" => Ok(true),
            other => Err(unsupported(other)),
        })?;
        let is_compressed = is_compressed.unwrap_or_default();
        let timeout = environment.read("TIMEOUT", |text| Ok(Duration::from_millis(text.parse()?)))?.unwrap_or(destinations.timeout);
        let mut headers = HeaderMap::from_iter([(USER_AGENT, HeaderValue::from_static(concat!(env!("CARGO_PKG_NAME"), "-rust/", env!("CARGO_PKG_VERSION"))))]);
        headers.extend(destinations.headers.clone());
        headers.extend(environment.read("HEADERS", header_list)?.unwrap_or_default());
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(protocol.content_type()));
        let is_grpc = protocol == Protocol::Grpc;
        let encoding = if is_grpc { HeaderName::from_static("grpc-encoding") } else { CONTENT_ENCODING };
        let gzip = HeaderValue::from_static("gzip");
        headers.extend(is_compressed.then(|| (encoding, gzip.clone())));
        headers.extend(is_grpc.then(|| [(TE, HeaderValue::from_static("trailers")), (HeaderName::from_static("grpc-accept-encoding"), gzip)]).into_iter().flatten());
        let connection = Connection {
            is_grpc,
            is_secure: endpoint.scheme() == "https",
            is_local: is_local(&endpoint),
            authority: environment.stated("CERTIFICATE"),
            certificate: environment.stated("CLIENT_CERTIFICATE"),
            key: environment.stated("CLIENT_KEY"),
        };
        let client = match clients.entry(connection) {
            Entry::Occupied(built) => built.get().clone(),
            Entry::Vacant(missing) => {
                let client = missing.key().client()?;
                missing.insert(client).clone()
            }
        };
        Ok(Self {
            client,
            endpoint,
            protocol,
            headers,
            timeout: if timeout.is_zero() { Duration::MAX } else { timeout },
            request_bytes: destinations.request_bytes.get(),
            response_bytes: destinations.response_bytes.get(),
            is_compressed,
        })
    }
}

fn scoped(signal: Signal, key: &str) -> String { format!("OTEL_EXPORTER_OTLP_{}_{key}", signal.to_string().to_ascii_uppercase()) }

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
        let attempts = (|| self.attempt(body.clone())).retry(ExponentialBuilder::default().with_jitter().without_max_times()).adjust(|failure, planned| {
            let delay = planned?.max(failure.retry_after()?);
            (started.elapsed().saturating_add(delay) < self.timeout).then_some(delay)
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
    let json = || excerpt(decode_json::<serde_json::Value>(body).ok()?.get("message")?.as_str()?);
    let protobuf = || excerpt(&tonic_types::Status::decode(body).ok()?.message);
    json().or_else(protobuf).or_else(|| excerpt(str::from_utf8(body).ok()?))
}

fn excerpt(text: &str) -> Option<String> {
    let text = text.trim();
    let (kept, _) = text.split_at(text.floor_char_boundary(4096));
    (!kept.is_empty()).then(|| kept.to_owned())
}
