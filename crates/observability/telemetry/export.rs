use core::error::Error;
use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io;
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use flate2::bufread::GzEncoder;
use http::Uri;
use http::uri::PathAndQuery;
use http_body_util::BodyExt;
use jiff::Timestamp;
use percent_encoding::percent_decode_str;
use prost::Message;
use reqwest::header::{CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER, USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::{Body, Certificate, Client, ClientBuilder, Identity, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, PickFirst, serde_as};
use tokio::time::{Instant, timeout};
use tonic::client::Grpc;
use tonic::codec::CompressionEncoding;
use tonic::{Code, Request};
use tonic_prost::ProstCodec;
use tonic_types::StatusExt;
use tower::service_fn;

use crate::http::read_body;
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
    compression: Option<CompressionEncoding>,
}

struct Environment(HashMap<String, OsString>);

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
    Grpc(#[from] tonic::Status),
    #[error("OTLP export exceeded its deadline")]
    Deadline(#[from] tokio::time::error::Elapsed),
    #[error("OTLP receiver answered outside the protocol")]
    Response(#[source] Box<dyn Error + Send + Sync>),
}

impl DeliveryError {
    #[must_use]
    pub fn refuses_batch(&self) -> bool {
        match self {
            Self::Status { status, .. } => matches!(*status, StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNPROCESSABLE_ENTITY),
            Self::Grpc(status) => match status.code() {
                Code::InvalidArgument => true,
                Code::ResourceExhausted => status.get_details_retry_info().is_none(),
                _ => is_oversized(status),
            },
            Self::RequestSize { .. } | Self::Encode(_) => true,
            Self::Setting { .. } | Self::Transport(_) | Self::ResponseSize { .. } | Self::Deadline(_) | Self::Response(_) => false,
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
                    Code::OutOfRange if is_oversized(status) => None,
                    Code::Cancelled | Code::DeadlineExceeded | Code::Aborted | Code::OutOfRange | Code::Unavailable | Code::DataLoss => Some(delay.unwrap_or_default()),
                    _ => None,
                }
            }
            Self::Transport(source) if source.is_connect() || source.is_request() => Some(Duration::ZERO),
            _ => None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl OtlpExporter {
    pub fn new(destinations: &Destinations, variables: impl IntoIterator<Item = (OsString, OsString)>) -> Result<Self, DeliveryError> {
        let named = |(name, value): (OsString, OsString)| Some((name.into_string().ok()?, value)).filter(|(name, value)| name.starts_with("OTEL_EXPORTER_OTLP_") && !value.is_empty());
        let environment = Environment(variables.into_iter().filter_map(named).collect());
        let route = |signal| Route::resolve(signal, destinations, &environment);
        Ok(Self(Arc::new([route(Signal::Metrics)?, route(Signal::Logs)?, route(Signal::Traces)?])))
    }

    pub async fn send(&self, batch: &Batch) -> Result<Delivery, DeliveryError> {
        let sent = batch.record_count();
        if sent == 0 {
            return Ok(Delivery::Accepted { warning: None });
        }
        let [metrics, logs, traces] = &*self.0;
        let route = match batch {
            Batch::Metrics(_) => metrics,
            Batch::Logs(_) => logs,
            Batch::Traces(_) => traces,
        };
        let started = Instant::now();
        let attempts = (|| route.attempt(batch)).retry(ExponentialBuilder::default().with_jitter().without_max_times()).adjust(|failure, planned| {
            let delay = planned?.max(failure.retry_after()?);
            (started.elapsed().saturating_add(delay) < route.timeout).then_some(delay)
        });
        let Receipt { rejected, error_message: reason } = timeout(route.timeout, attempts).await??;
        match u64::try_from(rejected) {
            Ok(0) => Ok(Delivery::Accepted { warning: Some(reason).filter(|warning| !warning.is_empty()) }),
            Ok(records) if records <= sent as u64 => Ok(Delivery::Rejected { records, reason }),
            Ok(_) | Err(_) => Err(DeliveryError::Response(format!("{rejected} rejected records for a batch of {sent}").into())),
        }
    }
}

// --- [SETTINGS]

impl Environment {
    fn read<T>(&self, signal: Signal, key: &str, parse: impl FnOnce(&str) -> Result<T, Box<dyn Error + Send + Sync>>) -> Result<Option<T>, DeliveryError> {
        let names = [scoped(signal, key), format!("OTEL_EXPORTER_OTLP_{key}")];
        let stated = names.into_iter().find_map(|name| self.0.get(&name).map(|value| (name, value)));
        stated.map(|(name, value)| value.to_str().ok_or_else(|| unsupported(&value.display().to_string())).and_then(parse).map_err(|source| DeliveryError::Setting { name, source })).transpose()
    }
}

impl Route {
    fn resolve(signal: Signal, destinations: &Destinations, environment: &Environment) -> Result<Self, DeliveryError> {
        let stated = destinations.signals.get(&signal).map(|target| (target, true)).or_else(|| destinations.base.as_ref().map(|target| (target, false)));
        let (protocol, address, is_scoped) = match stated {
            Some((target, is_scoped)) => (target.protocol.or_else(|| destinations.base.as_ref()?.protocol), Some(target.endpoint.to_string()), is_scoped),
            None => (
                environment.read(signal, "PROTOCOL", |text| text.parse().map_err(|_| unsupported(text)))?,
                environment.read(signal, "ENDPOINT", |text| Ok(text.to_owned()))?,
                environment.0.contains_key(&scoped(signal, "ENDPOINT")),
            ),
        };
        let protocol = protocol.unwrap_or_default();
        let invalid = |key| move |source| DeliveryError::Setting { name: scoped(signal, key), source };
        let (standard, path) = match protocol {
            Protocol::Grpc => ("http://localhost:4317", signal.grpc_path().to_owned()),
            Protocol::HttpProtobuf | Protocol::HttpJson => ("http://localhost:4318", if is_scoped { String::new() } else { format!("/v1/{signal}") }),
        };
        let address = address.unwrap_or_else(|| standard.to_owned());
        let address = match protocol {
            Protocol::Grpc if address.parse::<Uri>().is_ok_and(|uri| uri.scheme().is_none()) => {
                let is_insecure = environment.read(signal, "INSECURE", |text| Ok(text.to_ascii_lowercase().parse::<bool>()?))?.unwrap_or_default();
                format!("{}://{address}", if is_insecure { "http" } else { "https" })
            }
            _ => address,
        };
        let endpoint = address.parse::<Url>().map_err(|source| invalid("ENDPOINT")(source.into()))?;
        let mut endpoint = Some(endpoint).filter(|url| matches!(url.scheme(), "http" | "https")).ok_or_else(|| invalid("ENDPOINT")(unsupported(&address)))?;
        (!path.is_empty()).then(|| endpoint.set_path(&format!("{}{path}", endpoint.path().trim_end_matches('/'))));
        let compression = environment.read(signal, "COMPRESSION", |text| match text.to_ascii_lowercase().as_str() {
            "none" => Ok(None),
            "gzip" => Ok(Some(CompressionEncoding::Gzip)),
            other => Err(unsupported(other)),
        })?;
        let timeout = environment.read(signal, "TIMEOUT", |text| Ok(Duration::from_millis(text.parse()?)))?.unwrap_or(destinations.timeout);
        let agent = HeaderValue::from_static(concat!(env!("CARGO_PKG_NAME"), "-rust/", env!("CARGO_PKG_VERSION")));
        let mut headers = HeaderMap::from_iter([(USER_AGENT, agent)]);
        headers.extend(destinations.headers.clone());
        headers.extend(environment.read(signal, "HEADERS", header_list)?.unwrap_or_default());
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(protocol.content_type()));
        let file = |key| environment.read(signal, key, |name| Ok(fs_err::read(name)?));
        let identity = match (file("CLIENT_CERTIFICATE")?, file("CLIENT_KEY")?) {
            (Some(certificate), Some(key)) => Some(Identity::from_pem(&[certificate, key].join(&b'\n'))?),
            (None, None) => None,
            (Some(_), None) => return Err(invalid("CLIENT_KEY")("required with CLIENT_CERTIFICATE".into())),
            (None, Some(_)) => return Err(invalid("CLIENT_CERTIFICATE")("required with CLIENT_KEY".into())),
        };
        let roots = file("CERTIFICATE")?.as_deref().map(Certificate::from_pem_bundle).transpose()?.unwrap_or_default();
        let client = identity.into_iter().fold(Client::builder().redirect(Policy::none()).tls_certs_merge(roots), ClientBuilder::identity);
        let client = if protocol == Protocol::Grpc { client.http2_prior_knowledge() } else { client };
        Ok(Self {
            client: client.build()?,
            endpoint,
            protocol,
            headers,
            timeout: if timeout.is_zero() { Duration::MAX } else { timeout },
            request_bytes: destinations.request_bytes.get(),
            response_bytes: destinations.response_bytes.get(),
            compression: compression.flatten(),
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
    async fn attempt(&self, batch: &Batch) -> Result<Receipt, DeliveryError> {
        let reply = match (self.protocol, batch) {
            (Protocol::Grpc, Batch::Metrics(request)) => self.call(batch.signal(), request.clone()).await,
            (Protocol::Grpc, Batch::Logs(request)) => self.call(batch.signal(), request.clone()).await,
            (Protocol::Grpc, Batch::Traces(request)) => self.call(batch.signal(), request.clone()).await,
            (Protocol::HttpProtobuf | Protocol::HttpJson, _) => self.post(batch).await,
        };
        Ok(reply?.partial_success.unwrap_or_default())
    }

    fn sendable(&self, bytes: usize) -> Result<(), DeliveryError> { (bytes <= self.request_bytes).ok_or(DeliveryError::RequestSize { limit: self.request_bytes }) }

    async fn call<Export: Message + 'static>(&self, signal: Signal, export: Export) -> Result<Reply, DeliveryError> {
        self.sendable(export.encoded_len())?;
        let transport = service_fn(async |request: http::Request<tonic::body::Body>| {
            let (parts, body) = request.into_parts();
            let sent = self.client.post(self.endpoint.clone()).headers(self.headers.clone()).headers(parts.headers).body(body.collect().await?.to_bytes()).send().await;
            sent.map(http::Response::<Body>::from).map_err(|error| {
                let mut unavailable = tonic::Status::unavailable("no answer from the receiver");
                unavailable.set_source(Arc::new(error.without_url()));
                unavailable
            })
        });
        let client = Grpc::new(transport).max_encoding_message_size(self.request_bytes).max_decoding_message_size(self.response_bytes).accept_compressed(CompressionEncoding::Gzip);
        let mut client = self.compression.into_iter().fold(client, Grpc::send_compressed);
        Ok(client.unary(Request::new(export), PathAndQuery::from_static(signal.grpc_path()), ProstCodec::default()).await?.into_inner())
    }

    async fn post(&self, batch: &Batch) -> Result<Reply, DeliveryError> {
        let plain = batch.encode(self.protocol.encoding()).map_err(io::Error::from)?;
        self.sendable(plain.len())?;
        let request = self.client.post(self.endpoint.clone()).headers(self.headers.clone());
        let request = match self.compression {
            Some(_) => request.header(CONTENT_ENCODING, "gzip").body(read(GzEncoder::new(plain.as_slice(), flate2::Compression::default()))?),
            None => request.body(plain),
        };
        let answer = request.send().await.map_err(reqwest::Error::without_url)?;
        let (status, headers) = (answer.status(), answer.headers().clone());
        let reply = read_body(answer, self.response_bytes).await.map_err(DeliveryError::from).and_then(|reply| reply.ok_or(DeliveryError::ResponseSize { limit: self.response_bytes }));
        if !status.is_success() {
            return Err(DeliveryError::Status { status, retry_after: headers.get(RETRY_AFTER).and_then(retry_delay), message: reply.ok().and_then(|reply| error_message(&reply)) });
        }
        let (media, body) = (headers.get(CONTENT_TYPE), reply?);
        let decoded = match media.and_then(|media| Protocol::from_content_type(media.to_str().ok()?)) {
            _ if body.is_empty() => Ok(Reply::default()),
            Some(Protocol::HttpProtobuf) => Reply::decode(body).map_err(Into::into),
            Some(Protocol::HttpJson) => decode_json(&body).map_err(Into::into),
            Some(Protocol::Grpc) | None => Err(format!("content type {media:?} in place of {}", self.protocol.content_type()).into()),
        };
        decoded.map_err(DeliveryError::Response)
    }
}

fn is_oversized(status: &tonic::Status) -> bool {
    status.details().is_empty()
        && Error::source(status).is_none()
        && ["Error, decoded message length too large:", "Error, encoded message length too large:"].into_iter().any(|prefix| status.message().starts_with(prefix))
}

fn retry_delay(value: &HeaderValue) -> Option<Duration> {
    let text = value.to_str().ok()?.trim();
    text.parse().ok().map(Duration::from_secs).or_else(|| Duration::try_from(Timestamp::try_from(httpdate::parse_http_date(text).ok()?).ok()?.duration_since(Timestamp::now())).ok())
}

fn error_message(body: &[u8]) -> Option<String> {
    let json = || decode_json::<serde_json::Value>(body).ok()?.get("message")?.as_str().map(str::to_owned);
    let protobuf = || tonic_types::Status::decode(body).ok().map(|status| status.message);
    let text = || str::from_utf8(body).ok().map(|text| text.trim().to_owned());
    [json(), protobuf(), text()].into_iter().flatten().find(|message| !message.is_empty())
}
