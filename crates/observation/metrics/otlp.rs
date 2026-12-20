use core::fmt;
use core::time::Duration;
use std::collections::BTreeMap;
use std::env::{self, VarError};
use std::sync::Arc;

use opentelemetry_proto::tonic::collector::logs::v1::logs_service_client::LogsServiceClient;
use opentelemetry_proto::tonic::collector::logs::v1::{ExportLogsServiceRequest, ExportLogsServiceResponse};
use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_client::MetricsServiceClient;
use opentelemetry_proto::tonic::collector::metrics::v1::{ExportMetricsServiceRequest, ExportMetricsServiceResponse};
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_client::TraceServiceClient;
use opentelemetry_proto::tonic::collector::trace::v1::{ExportTraceServiceRequest, ExportTraceServiceResponse};
use prost::Message;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};
use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tonic::Request;
use tonic::metadata::MetadataMap;
use tonic::transport::{Channel, ClientTlsConfig, Endpoint};

use crate::error::ExportError;

#[derive(Debug, Clone, Copy, Default, strum::Display, strum::EnumString)]
pub enum Protocol {
    #[strum(serialize = "grpc")]
    Grpc,
    #[default]
    #[strum(serialize = "http/protobuf")]
    HttpProtobuf,
    #[strum(serialize = "http/json")]
    HttpJson,
}

#[derive(Debug, Clone)]
pub struct Destination {
    pub endpoint: Url,
    pub protocol: Option<Protocol>,
}

#[derive(Debug, Clone, Default)]
pub struct Exporters {
    pub base: Option<Destination>,
    pub signals: BTreeMap<Signal, Destination>,
}

const REQUEST_LIMIT: usize = 64 * 1024 * 1024;
const RESPONSE_LIMIT: usize = 4 * 1024 * 1024;

// --- [SIGNALS] --------------------------------------------------------------------------

macro_rules! metrics_data {
    ($data:expr, $metric:ident => $common:expr) => {
metrics_data!($data, $metric => $common, $common)
    };
    ($data:expr, $metric:ident => $common:expr, $summary:expr) => {
        match $data {
            opentelemetry_proto::tonic::metrics::v1::metric::Data::Gauge($metric) => $common,
            opentelemetry_proto::tonic::metrics::v1::metric::Data::Sum($metric) => $common,
            opentelemetry_proto::tonic::metrics::v1::metric::Data::Histogram($metric) => $common,
            opentelemetry_proto::tonic::metrics::v1::metric::Data::ExponentialHistogram($metric) => $common,
            opentelemetry_proto::tonic::metrics::v1::metric::Data::Summary($metric) => $summary,
        }
    };
}

#[cfg(feature = "history")]
pub(super) use metrics_data;

macro_rules! signals {
    ($($signal:ident($name:literal, $body:ident, $response:ident, $client:ident, $count:ident)),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, strum::AsRefStr, strum::IntoStaticStr, strum::Display, strum::EnumString)]
        #[serde(rename_all = "snake_case")]
        #[strum(serialize_all = "snake_case")]
        pub enum Signal { $($signal),+ }

        impl Signal {
            const COUNT: usize = [$(Self::$signal),+].len();

            const fn variables(self) -> (&'static str, &'static str) {
                match self {
                    $(Self::$signal => (concat!("OTEL_EXPORTER_OTLP_", $name, "_ENDPOINT"), concat!("OTEL_EXPORTER_OTLP_", $name, "_PROTOCOL"))),+
                }
            }
        }

        #[derive(Debug, Clone, Serialize)]
        #[serde(tag = "signal", content = "data", rename_all = "snake_case")]
        pub enum Batch { $($signal($body)),+ }

        impl Batch {
            #[must_use]
            pub const fn signal(&self) -> Signal { match self { $(Self::$signal(_) => Signal::$signal),+ } }
            pub fn decode(signal: Signal, bytes: &[u8]) -> Result<Self, prost::DecodeError> { match signal { $(Signal::$signal => $body::decode(bytes).map(Self::$signal)),+ } }
            pub fn decode_json(signal: Signal, bytes: &[u8]) -> Result<Self, serde_json::Error> { match signal { $(Signal::$signal => serde_json::from_slice(bytes).map(Self::$signal)),+ } }
            pub(super) fn encoded_len(&self) -> usize { match self { $(Self::$signal(request) => request.encoded_len()),+ } }
            pub(super) fn encode(&self) -> Vec<u8> { match self { $(Self::$signal(request) => request.encode_to_vec()),+ } }

            fn http_body(&self, encoding: Encoding) -> Result<Vec<u8>, serde_json::Error> {
                match encoding {
                    Encoding::Protobuf => Ok(self.encode()),
                    Encoding::Json => match self { $(Self::$signal(request) => serde_json::to_vec(request)),+ },
                }
            }

            async fn grpc(&self, channel: Channel, metadata: MetadataMap, timeout: Duration) -> Result<Option<(i64, String)>, ExportError> {
                match self {
                    $(Self::$signal(body) => {
                        let mut request = Request::new(body.clone());
                        *request.metadata_mut() = metadata;
                        request.set_timeout(timeout);
                        let mut client = $client::new(channel).max_encoding_message_size(REQUEST_LIMIT).max_decoding_message_size(RESPONSE_LIMIT);
                        let reply = client.export(request).await.map_err(|status| ExportError::Grpc(Box::new(status)))?.into_inner();
                        Ok(reply.partial_success.map(|p| (p.$count, p.error_message)))
                    }),+
                }
            }
        }

        impl Signal {
            fn partial(self, bytes: &[u8], encoding: Encoding) -> Result<Option<(i64, String)>, ExportError> {
                match self {
                    $(Self::$signal => {
                        let reply: $response = match encoding {
                            Encoding::Protobuf => Message::decode(bytes)?,
                            Encoding::Json => serde_json::from_slice(bytes)?,
                        };
                        Ok(reply.partial_success.map(|p| (p.$count, p.error_message)))
                    }),+
                }
            }
        }
    };
}

signals!(
    Metrics("METRICS", ExportMetricsServiceRequest, ExportMetricsServiceResponse, MetricsServiceClient, rejected_data_points),
    Logs("LOGS", ExportLogsServiceRequest, ExportLogsServiceResponse, LogsServiceClient, rejected_log_records),
    Traces("TRACES", ExportTraceServiceRequest, ExportTraceServiceResponse, TraceServiceClient, rejected_spans),
);

impl Batch {
    #[must_use]
    pub fn is_empty(&self) -> bool { self.cardinality() == 0 }

    pub(super) fn cardinality(&self) -> usize {
        match self {
            Self::Metrics(_) => self.metric_data().map(|data| metrics_data!(data, points => points.data_points.len())).sum(),
            Self::Logs(_) => self.logs().count(),
            Self::Traces(_) => self.spans().count(),
        }
    }
}

// --- [EXPORT] ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Collector {
    client: Client,
    configuration: Configuration,
    channels: Arc<[Mutex<Option<(Url, Channel)>>; Signal::COUNT]>,
}

#[derive(Clone)]
enum Configuration {
    Environment(Exporters),
    Explicit { endpoint: Destination, headers: HeaderMap, timeout: Duration },
}

impl fmt::Debug for Collector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct("Collector").finish_non_exhaustive() }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
pub enum Delivery {
    Accepted { warning: Option<String> },
    Rejected { records: u64, reason: String },
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Encoding {
    Protobuf,
    Json,
}

impl Encoding {
    pub fn from_content_type(value: &str) -> Option<Self> {
        let media_type = value.split(';').next()?.trim();
        [Self::Protobuf, Self::Json].into_iter().find(|encoding| media_type.eq_ignore_ascii_case(encoding.content_type()))
    }

    pub const fn content_type(self) -> &'static str {
        match self {
            Self::Protobuf => "application/x-protobuf",
            Self::Json => "application/json",
        }
    }
}

impl Exporters {
    const ENDPOINT: &'static str = "OTEL_EXPORTER_OTLP_ENDPOINT";
    const PROTOCOL: &'static str = "OTEL_EXPORTER_OTLP_PROTOCOL";

    pub fn variables(&self) -> impl Iterator<Item = (&'static str, String)> {
        let protocol = self.base.as_ref().and_then(|base| base.protocol).unwrap_or_default();
        self.base.iter().map(|base| (Self::ENDPOINT, base.endpoint.to_string()))
            .chain([(Self::PROTOCOL, protocol.to_string())])
            .chain(self.signals.iter().flat_map(|(signal, target)| {
                let (url, transport) = signal.variables();
                [(url, target.endpoint.to_string())].into_iter().chain(target.protocol.map(|value| (transport, value.to_string())))
            }))
    }

    fn resolve(&self, signal: Signal) -> Result<(Url, Protocol, bool), ExportError> {
        let (url, transport) = signal.variables();
        let target = self.signals.get(&signal);
        let protocol = |key| variable(key)?.map(|name| name.parse().map_err(|_| ExportError::Protocol(name))).transpose();
        let protocol = match protocol(transport)?.or_else(|| target.and_then(|target| target.protocol)) {
            Some(value) => value,
            None => protocol(Self::PROTOCOL)?.or_else(|| self.base.as_ref().and_then(|base| base.protocol)).unwrap_or_default(),
        };
        let endpoint = |key| variable(key)?.as_deref().map(Url::parse).transpose().map_err(ExportError::from);
        match endpoint(url)?.or_else(|| target.map(|target| target.endpoint.clone())) {
            Some(url) => Ok((url, protocol, true)),
            None => {
                let default = match protocol {
                    Protocol::Grpc => "http://localhost:4317",
                    Protocol::HttpProtobuf | Protocol::HttpJson => "http://localhost:4318",
                };
                let base = endpoint(Self::ENDPOINT)?.or_else(|| self.base.as_ref().map(|target| target.endpoint.clone()));
                Ok((base.map_or_else(|| Url::parse(default), Ok)?, protocol, false))
            }
        }
    }
}

impl Collector {
    #[must_use]
    pub fn new(client: Client, endpoint: Destination, headers: HeaderMap, timeout: Duration) -> Self {
        Self { client, configuration: Configuration::Explicit { endpoint, headers, timeout }, channels: Arc::default() }
    }

    pub fn from_env(default: Exporters) -> Result<Self, ExportError> {
        let client = Client::builder().redirect(reqwest::redirect::Policy::none()).build()?;
        Ok(Self { client, configuration: Configuration::Environment(default), channels: Arc::default() })
    }

    pub async fn send(&self, batch: &Batch) -> Result<Delivery, ExportError> {
        let sent = batch.cardinality();
        match sent {
            0 => Ok(Delivery::Accepted { warning: None }),
            _ => {
                size(batch.encoded_len(), REQUEST_LIMIT, "request")?;
                let (mut url, mut headers, timeout, protocol, exact) = self.destination(batch.signal())?;
                let partial = match protocol {
                    Protocol::Grpc =>
                        tokio::time::timeout(timeout, async {
                            let channel = self.channel(batch.signal(), url).await?;
                            batch.grpc(channel, MetadataMap::from_headers(headers), timeout).await
                        })
                        .await??,
                    Protocol::HttpProtobuf | Protocol::HttpJson => {
                        (!exact)
                            .then(|| {
                                url.path_segments_mut().map_err(|()| ExportError::Endpoint).map(|mut path| {
                                    path.pop_if_empty().extend(["v1", batch.signal().as_ref()]);
                                })
                            })
                            .transpose()?;
                        let encoding = match protocol {
                            Protocol::HttpJson => Encoding::Json,
                            _ => Encoding::Protobuf,
                        };
                        let expected = encoding.content_type();
                        let body = batch.http_body(encoding)?;
                        size(body.len(), REQUEST_LIMIT, "request")?;
                        headers.insert(CONTENT_TYPE, HeaderValue::from_static(expected));
                        let mut response = self.client.post(url).timeout(timeout).headers(headers).body(body).send().await.map_err(reqwest::Error::without_url)?;
                        match response.status() {
                            StatusCode::OK => {
                                let mut bytes = Vec::new();
                                while let Some(chunk) = response.chunk().await.map_err(reqwest::Error::without_url)? {
                                    size(bytes.len().saturating_add(chunk.len()), RESPONSE_LIMIT, "response")?;
                                    bytes.extend_from_slice(&chunk);
                                }
                                let actual = response.headers().get(CONTENT_TYPE);
                                let compatible = match actual {
                                    Some(value) => value.to_str().ok().and_then(Encoding::from_content_type) == Some(encoding),
                                    None => bytes.is_empty() && encoding == Encoding::Protobuf,
                                };
                                compatible.then_some(()).ok_or_else(|| ExportError::ContentType { actual: actual.cloned(), expected })?;
                                batch.signal().partial(&bytes, encoding)?
                            }
                            status => return Err(ExportError::Status { status, retry_after: response.headers().get(RETRY_AFTER).cloned() }),
                        }
                    }
                };
                match partial {
                    None => Ok(Delivery::Accepted { warning: None }),
                    Some((0, warning)) => Ok(Delivery::Accepted { warning: (!warning.is_empty()).then_some(warning) }),
                    Some((reported, reason)) => u64::try_from(reported)
                        .ok()
                        .filter(|&records| u128::from(records) <= sent as u128)
                        .map(|records| Delivery::Rejected { records, reason })
                        .ok_or(ExportError::Count { sent, reported }),
                }
            }
        }
    }

    async fn channel(&self, signal: Signal, url: Url) -> Result<Channel, ExportError> {
        let mut cached = self.channels[signal as usize].lock().await;
        match cached.as_ref() {
            Some((previous, channel)) if previous == &url => Ok(channel.clone()),
            _ => {
                let endpoint = Endpoint::from_shared(url.to_string())?;
                let endpoint = match url.scheme() {
                    "https" => endpoint.tls_config(ClientTlsConfig::new().with_enabled_roots())?,
                    _ => endpoint,
                };
                let channel = endpoint.connect().await?;
                *cached = Some((url, channel.clone()));
                Ok(channel)
            }
        }
    }

    fn destination(&self, signal: Signal) -> Result<(Url, HeaderMap, Duration, Protocol, bool), ExportError> {
        let selected = match &self.configuration {
            Configuration::Explicit { endpoint, headers, timeout } => (endpoint.endpoint.clone(), headers.clone(), *timeout, endpoint.protocol.unwrap_or_default(), false),
            Configuration::Environment(declared) => {
                let (url, protocol, exact) = declared.resolve(signal)?;
                let signal = signal.as_ref().to_ascii_uppercase();
                let specific = |key| variable(&format!("OTEL_EXPORTER_OTLP_{signal}_{key}"));
                let setting = |key| specific(key)?.map_or_else(|| variable(&format!("OTEL_EXPORTER_OTLP_{key}")), |value| Ok(Some(value)));
                let timeout = setting("TIMEOUT")?.map(|value| value.parse().map(Duration::from_millis)).transpose()?.unwrap_or(Duration::from_secs(10));
                let headers = setting("HEADERS")?.as_deref().map(parse_headers).transpose()?.unwrap_or_default();
                (url, headers, timeout, protocol, exact)
            }
        };
        (matches!(selected.0.scheme(), "http" | "https") && selected.0.has_host()).then_some(selected).ok_or(ExportError::Endpoint)
    }
}

fn size(bytes: usize, limit: usize, direction: &'static str) -> Result<(), ExportError> { (bytes <= limit).then_some(()).ok_or(ExportError::Size { direction, limit }) }

fn variable(name: &str) -> Result<Option<String>, ExportError> {
    match env::var(name) {
        Ok(value) => Ok((!value.is_empty()).then_some(value)),
        Err(VarError::NotPresent) => Ok(None),
        Err(source) => Err(ExportError::Environment { name: name.to_owned(), source }),
    }
}

fn parse_headers(text: &str) -> Result<HeaderMap, ExportError> {
    text.split_terminator(',')
        .map(|pair| {
            let (key, value) = pair.trim().split_once('=').ok_or(ExportError::Headers)?;
            let value = percent_encoding::percent_decode_str(value.trim()).decode_utf8().map_err(|_| ExportError::Headers)?;
            let name = HeaderName::from_bytes(key.trim().as_bytes()).map_err(|_| ExportError::Headers)?;
            let mut value = HeaderValue::from_str(&value).map_err(|_| ExportError::Headers)?;
            value.set_sensitive(true);
            Ok((name, value))
        })
        .collect()
}

pub fn unix_nanos(time: jiff::Timestamp) -> Option<u64> { u64::try_from(time.as_nanosecond()).ok().filter(|&nanos| nanos != 0) }
