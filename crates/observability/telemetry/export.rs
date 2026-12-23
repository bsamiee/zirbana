mod settings;

use core::fmt;
use core::time::Duration;
use std::io::{self, Read};
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use flate2::bufread::GzEncoder;
use http_body_util::{BodyExt, Collected, Limited};
use jiff::Timestamp;
use jiff::fmt::rfc2822;
use opentelemetry_proto::tonic::collector::{logs, metrics, trace};
use prost::Message;
use reqwest::header::{CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER, USER_AGENT};
use reqwest::{Body, Client, ClientBuilder, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, PickFirst, serde_as};
use tokio::sync::OnceCell;
use tokio::time::{Instant, timeout};
use tonic::codec::CompressionEncoding;
use tonic::metadata::MetadataMap;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};
use tonic::{Code, Extensions, Request};
use tonic_types::StatusExt;

pub use self::settings::{Destination, Destinations, Protocol, SettingError};
use self::settings::{Variables, compression, headers, invalid};
use crate::signals::{Batch, Encoding, Signal, decode_json};

// --- [VALUES] --------------------------------------------------------------------------

const REQUEST_LIMIT: usize = 64 * 1024 * 1024;
const RESPONSE_LIMIT: usize = 4 * 1024 * 1024;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct OtlpExporter {
    client: Client,
    variables: Variables,
    headers: HeaderMap,
    timeout: Duration,
    routes: Arc<Routes>,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
pub enum Delivery {
    Accepted { warning: Option<String> },
    Rejected { records: u64, reason: String },
}

struct Route {
    transport: Transport,
    headers: HeaderMap,
    limit: Duration,
    compression: Option<CompressionEncoding>,
}

enum Transport {
    Grpc(Channel),
    Http { client: Client, url: Url, encoding: Encoding },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reply {
    partial_success: Option<Receipt>,
}

#[serde_as]
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Receipt {
    #[serde_as(as = "PickFirst<(_, DisplayFromStr)>")]
    #[serde(rename = "rejectedDataPoints", alias = "rejectedLogRecords", alias = "rejectedSpans")]
    rejected: i64,
    error_message: String,
}

macro_rules! services {
    ($($module:ident: $signal:ident($service:ident::$client:ident, $response:ident, $rejected:ident)),+ $(,)?) => {
        #[derive(Default)]
        struct Routes { $($module: OnceCell<Route>),+ }

        impl Routes {
            const fn cell(&self, signal: Signal) -> &OnceCell<Route> { match signal { $(Signal::$signal => &self.$module),+ } }
        }

        impl Receipt {
            fn decode(signal: Signal, reply: &[u8]) -> Result<Self, prost::DecodeError> { match signal { $(Signal::$signal => $module::v1::$response::decode(reply).map(Self::from)),+ } }
        }

        $(impl From<$module::v1::$response> for Receipt {
            fn from(reply: $module::v1::$response) -> Self { reply.partial_success.map_or_default(|partial| Self { rejected: partial.$rejected, error_message: partial.error_message }) }
        })+

        impl Route {
            async fn call(&self, channel: Channel, batch: &Batch) -> Result<Receipt, DeliveryError> {
                match batch { $(Batch::$signal(request) => {
                    let client = $module::v1::$service::$client::new(channel).max_decoding_message_size(RESPONSE_LIMIT).accept_compressed(CompressionEncoding::Gzip);
                    let mut client = self.compression.into_iter().fold(client, $module::v1::$service::$client::send_compressed);
                    let request = Request::from_parts(MetadataMap::from_headers(self.headers.clone()), Extensions::default(), request.clone());
                    Ok(client.export(request).await?.into_inner().into())
                }),+ }
            }
        }
    };
}

services!(
    metrics: Metrics(metrics_service_client::MetricsServiceClient, ExportMetricsServiceResponse, rejected_data_points),
    logs: Logs(logs_service_client::LogsServiceClient, ExportLogsServiceResponse, rejected_log_records),
    trace: Traces(trace_service_client::TraceServiceClient, ExportTraceServiceResponse, rejected_spans),
);

#[derive(Debug, thiserror::Error)]
pub enum DeliveryError {
    #[error("invalid OTLP setting {name}")]
    Setting { name: String, source: SettingError },
    #[error("encode OTLP body")]
    Encode(#[from] io::Error),
    #[error("send OTLP")]
    Transport(#[from] reqwest::Error),
    #[error("OTLP receiver returned HTTP {status}{}", message.as_deref().map_or_else(String::new, |text| format!(": {text}")))]
    Status { status: StatusCode, retry_after: Option<Duration>, message: Option<String> },
    #[error("OTLP receiver returned content type {actual:?}, expected {expected}")]
    ContentType { actual: Option<HeaderValue>, expected: &'static str },
    #[error("OTLP {direction} exceeded {limit} bytes")]
    Size { direction: &'static str, limit: usize },
    #[error("connect to OTLP")]
    Connect(#[from] tonic::transport::Error),
    #[error("OTLP receiver returned gRPC status")]
    Grpc(#[source] Box<tonic::Status>),
    #[error("OTLP export exceeded its deadline")]
    Deadline(#[from] tokio::time::error::Elapsed),
    #[error("decode OTLP response")]
    Response(#[from] prost::DecodeError),
    #[error("OTLP JSON")]
    Json(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("OTLP receiver reported {reported} rejected records for a batch of {sent}")]
    Count { reported: i64, sent: usize },
}

impl From<tonic::Status> for DeliveryError {
    fn from(status: tonic::Status) -> Self { Self::Grpc(Box::new(status)) }
}

impl From<(String, SettingError)> for DeliveryError {
    fn from((name, source): (String, SettingError)) -> Self { Self::Setting { name, source } }
}

impl DeliveryError {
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

impl fmt::Debug for OtlpExporter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_struct("OtlpExporter").finish_non_exhaustive() }
}

impl OtlpExporter {
    #[must_use]
    pub fn new(client: Client, destinations: &Destinations, headers: HeaderMap, timeout: Duration) -> Self {
        Self { client, variables: Variables::from(destinations), headers, timeout, routes: Arc::default() }
    }

    pub fn from_env(default: &Destinations) -> Result<Self, DeliveryError> {
        let agent = (USER_AGENT, HeaderValue::from_static(concat!(env!("CARGO_PKG_NAME"), "-rust/", env!("CARGO_PKG_VERSION"))));
        let mut exporter = Self::new(connect(None, None)?, default, HeaderMap::from_iter([agent]), Duration::from_secs(10));
        exporter.variables.extend_from_env();
        Ok(exporter)
    }

    pub async fn send(&self, batch: &Batch) -> Result<Delivery, DeliveryError> {
        match batch.record_count() {
            0 => Ok(Delivery::Accepted { warning: None }),
            sent => {
                let route = self.routes.cell(batch.signal()).get_or_try_init(async || self.resolve(batch.signal())).await?;
                let started = Instant::now();
                let attempts = (|| route.attempt(batch)).retry(ExponentialBuilder::default().with_jitter().without_max_times()).adjust(|failure, planned| {
                    let delay = planned?.max(failure.retry_after()?);
                    (started.elapsed().saturating_add(delay) < route.limit).then_some(delay)
                });
                let Receipt { rejected, error_message: reason } = timeout(route.limit, attempts).await??;
                match u64::try_from(rejected) {
                    Ok(0) => Ok(Delivery::Accepted { warning: Some(reason).filter(|warning| !warning.is_empty()) }),
                    Ok(records) if records <= sent as u64 => Ok(Delivery::Rejected { records, reason }),
                    Ok(_) | Err(_) => Err(DeliveryError::Count { reported: rejected, sent }),
                }
            }
        }
    }

    fn resolve(&self, signal: Signal) -> Result<Route, DeliveryError> {
        let variables = &self.variables;
        let limit = variables.read(signal, "TIMEOUT", settings::timeout)?.unwrap_or(self.timeout);
        let compression = variables.read(signal, "COMPRESSION", compression)?;
        let mut route_headers = self.headers.clone();
        route_headers.extend(variables.read(signal, "HEADERS", headers)?);
        let file = |key| variables.read(signal, key, |path| Ok(path.map(fs_err::read).transpose()?));
        let authority = file("CERTIFICATE")?;
        let missing = |present: &str, absent: &str| DeliveryError::Setting { name: variables.name(signal, present, absent), source: invalid(&format!("required with {present}")) };
        let identity = match (file("CLIENT_CERTIFICATE")?, file("CLIENT_KEY")?) {
            (None, None) => None,
            (Some(certificate), Some(key)) => Some((certificate, key)),
            (Some(_), None) => return Err(missing("CLIENT_CERTIFICATE", "CLIENT_KEY")),
            (None, Some(_)) => return Err(missing("CLIENT_KEY", "CLIENT_CERTIFICATE")),
        };
        let mut http = |encoding: Encoding| {
            let url = variables.read(signal, "ENDPOINT", |text| {
                let text = text.unwrap_or("http://localhost:4318");
                let mut url = Some(text.parse::<Url>()?).filter(|url| matches!(url.scheme(), "http" | "https")).ok_or_else(|| invalid(text))?;
                (!variables.is_scoped(signal, "ENDPOINT")).then(|| url.set_path(&format!("{}/v1/{signal}", url.path().trim_end_matches('/'))));
                Ok(url)
            })?;
            route_headers.insert(CONTENT_TYPE, HeaderValue::from_static(encoding.content_type()));
            match compression {
                Some(_) => route_headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip")),
                None => route_headers.remove(CONTENT_ENCODING),
            };
            let combined = identity.as_ref().map(|(certificate, key)| [certificate.as_slice(), key.as_slice()].join(&b'\n'));
            let client = if authority.is_some() || combined.is_some() { connect(authority.as_deref(), combined.as_deref())? } else { self.client.clone() };
            Ok::<_, DeliveryError>(Transport::Http { client, url, encoding })
        };
        let transport = match variables.read(signal, "PROTOCOL", |text| text.map_or(Ok(Protocol::default()), str::parse))? {
            Protocol::HttpProtobuf => http(Encoding::Protobuf)?,
            Protocol::HttpJson => http(Encoding::Json)?,
            Protocol::Grpc => {
                let scheme = variables.read(signal, "INSECURE", |text| match text.map(str::to_ascii_lowercase).as_deref() {
                    Some("true") => Ok("http"),
                    None | Some("false") => Ok("https"),
                    Some(other) => Err(invalid(other)),
                })?;
                let target = variables.read(signal, "ENDPOINT", |text| {
                    let target = Endpoint::from_shared(text.unwrap_or("http://localhost:4317").to_owned())?;
                    Ok(if target.uri().scheme().is_some() { target } else { Endpoint::from_shared(format!("{scheme}://{}", target.uri()))? })
                })?;
                let roots = ClientTlsConfig::new().with_enabled_roots().ca_certificates(authority.map(Certificate::from_pem));
                let tls = identity.into_iter().fold(roots, |tls, (certificate, key)| tls.identity(Identity::from_pem_vec(certificate, key)));
                Transport::Grpc(if target.uri().scheme_str() == Some("https") { target.tls_config(tls)? } else { target }.connect_lazy())
            }
        };
        Ok(Route { transport, headers: route_headers, limit: if limit.is_zero() { Duration::MAX } else { limit }, compression })
    }
}

fn connect(authority: Option<&[u8]>, identity: Option<&[u8]>) -> reqwest::Result<Client> {
    let roots = authority.map(reqwest::Certificate::from_pem_bundle).transpose()?.unwrap_or_default();
    let identity = identity.map(reqwest::Identity::from_pem).transpose()?;
    identity.into_iter().fold(Client::builder().redirect(reqwest::redirect::Policy::none()).tls_certs_merge(roots), ClientBuilder::identity).build()
}

impl Route {
    async fn attempt(&self, batch: &Batch) -> Result<Receipt, DeliveryError> {
        let sendable = |bytes| (bytes <= REQUEST_LIMIT).ok_or(DeliveryError::Size { direction: "request", limit: REQUEST_LIMIT });
        match &self.transport {
            Transport::Grpc(channel) => sendable(batch.encoded_len()).map(|()| self.call(channel.clone(), batch))?.await,
            Transport::Http { client, url, encoding } => {
                let plain = batch.encode(*encoding).map_err(io::Error::from)?;
                sendable(plain.len())?;
                let body = match self.compression {
                    Some(_) => {
                        let mut encoded = Vec::new();
                        GzEncoder::new(plain.as_slice(), flate2::Compression::default()).read_to_end(&mut encoded)?;
                        encoded
                    }
                    None => plain,
                };
                let response = client.post(url.clone()).headers(self.headers.clone()).body(body).send().await.map_err(reqwest::Error::without_url)?;
                let (status, headers) = (response.status(), response.headers().clone());
                let reply = Limited::new(Body::from(response), RESPONSE_LIMIT).collect().await.map(Collected::to_bytes);
                let reply = reply.map_err(|error| error.downcast::<reqwest::Error>().map_or(DeliveryError::Size { direction: "response", limit: RESPONSE_LIMIT }, |error| error.without_url().into()));
                let media = headers.get(CONTENT_TYPE).and_then(|media| Encoding::from_content_type(media.to_str().ok()?));
                match (status.is_success(), reply, media) {
                    (false, reply, media) =>
                        Err(DeliveryError::Status { status, retry_after: headers.get(RETRY_AFTER).and_then(retry_delay), message: reply.ok().and_then(|reply| error_message(&reply, media)) }),
                    (true, Err(error), _) => Err(error),
                    (true, Ok(reply), _) if reply.is_empty() => Ok(Receipt::default()),
                    (true, Ok(reply), Some(Encoding::Protobuf)) => Ok(Receipt::decode(batch.signal(), &reply)?),
                    (true, Ok(reply), Some(Encoding::Json)) => Ok(decode_json::<Reply>(&reply)?.partial_success.unwrap_or_default()),
                    (true, Ok(_), None) => Err(DeliveryError::ContentType { actual: headers.get(CONTENT_TYPE).cloned(), expected: encoding.content_type() }),
                }
            }
        }
    }
}

fn is_oversized(status: &tonic::Status) -> bool {
    status.details().is_empty()
        && core::error::Error::source(status).is_none()
        && ["Error, decoded message length too large:", "Error, encoded message length too large:"].into_iter().any(|prefix| status.message().starts_with(prefix))
}

fn retry_delay(value: &HeaderValue) -> Option<Duration> {
    let text = value.to_str().ok()?.trim();
    text.parse().ok().map(Duration::from_secs).or_else(|| Duration::try_from(rfc2822::parse(text).ok()?.timestamp().duration_since(Timestamp::now())).ok())
}

fn error_message(body: &[u8], media: Option<Encoding>) -> Option<String> {
    let text = || str::from_utf8(body).ok().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned);
    let json = || decode_json::<serde_json::Value>(body).ok().and_then(|value| value.get("message")?.as_str().map(str::to_owned)).filter(|message| !message.is_empty());
    let protobuf = || tonic_types::Status::decode(body).map(|status| (!status.message.is_empty()).then_some(status.message));
    match media {
        Some(Encoding::Protobuf) => protobuf().unwrap_or_else(|_| text()),
        Some(Encoding::Json) => json().or_else(text),
        None => protobuf().ok().flatten().or_else(json).or_else(text),
    }
}
