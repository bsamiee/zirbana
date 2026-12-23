use core::fmt;
use core::time::Duration;
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::io::{self, Read};
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use flate2::bufread::GzEncoder;
use http_body_util::{BodyExt, Collected, Limited};
use jiff::Timestamp;
use jiff::fmt::rfc2822;
use opentelemetry_proto::tonic::collector::{logs, metrics, trace};
use percent_encoding::percent_decode_str;
use prost::Message;
use reqwest::header::{CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER, USER_AGENT};
use reqwest::{Body, Client, ClientBuilder, Url};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, PickFirst, serde_as};
use tokio::sync::OnceCell;
use tokio::time::{Instant, timeout};
use tonic::codec::CompressionEncoding;
use tonic::metadata::MetadataMap;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};
use tonic::{Extensions, Request};

use crate::errors::{ExportFailure, InvalidSetting};
use crate::records::decode_json;

const REQUEST_LIMIT: usize = 64 * 1024 * 1024;
const RESPONSE_LIMIT: usize = 4 * 1024 * 1024;

// --- [SIGNALS] -------------------------------------------------------------------------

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
    ($($module:ident: $signal:ident($name:literal, $service:ident::$client:ident, $request:ident, $response:ident, $rejected:ident)),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, strum::IntoStaticStr, strum::Display, strum::EnumString)]
        #[serde(rename_all = "snake_case")]
        #[strum(serialize_all = "snake_case")]
        pub enum Signal { $($signal),+ }

        impl Signal {
            const fn names(self) -> [&'static str; 2] { match self { $(Self::$signal => [concat!("OTEL_EXPORTER_OTLP_", $name, "_ENDPOINT"), concat!("OTEL_EXPORTER_OTLP_", $name, "_PROTOCOL")]),+ } }
            const fn cached(self, routes: &Routes) -> &OnceCell<Route> { match self { $(Self::$signal => &routes.$module),+ } }
            fn receipt(self, reply: &[u8]) -> Result<Receipt, prost::DecodeError> { match self { $(Self::$signal => $module::v1::$response::decode(reply).map(Receipt::from)),+ } }
        }

        #[derive(Debug, Clone, Serialize)]
        #[serde(tag = "signal", content = "data", rename_all = "snake_case")]
        pub enum Batch { $($signal($module::v1::$request)),+ }

        impl Batch {
            #[must_use]
            pub const fn signal(&self) -> Signal { match self { $(Self::$signal(_) => Signal::$signal),+ } }
            pub fn decode(signal: Signal, bytes: &[u8]) -> Result<Self, prost::DecodeError> { match signal { $(Signal::$signal => Message::decode(bytes).map(Self::$signal)),+ } }
            pub fn decode_json(signal: Signal, text: &[u8]) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> {
                match signal { $(Signal::$signal => decode_json(text).map(Self::$signal)),+ }
            }
            pub(super) fn encoded_len(&self) -> usize { match self { $(Self::$signal(request) => request.encoded_len()),+ } }
            pub(super) fn encode(&self) -> Vec<u8> { match self { $(Self::$signal(request) => request.encode_to_vec()),+ } }

            fn body(&self, encoding: Encoding) -> io::Result<Vec<u8>> {
                match (encoding, self) { (Encoding::Protobuf, _) => Ok(self.encode()), $((Encoding::Json, Self::$signal(request)) => Ok(serde_json::to_vec(request)?)),+ }
            }

            async fn call(&self, channel: Channel, route: &Route) -> Result<Receipt, ExportFailure> {
                match self { $(Self::$signal(request) => {
                    let client = $module::v1::$service::$client::new(channel).max_decoding_message_size(RESPONSE_LIMIT).accept_compressed(CompressionEncoding::Gzip);
                    let mut client = route.compression.into_iter().fold(client, $module::v1::$service::$client::send_compressed);
                    let request = Request::from_parts(MetadataMap::from_headers(route.headers.clone()), Extensions::default(), request.clone());
                    Ok(client.export(request).await?.into_inner().into())
                }),+ }
            }
        }

        #[derive(Default)]
        struct Routes { $($module: OnceCell<Route>),+ }

        $(impl From<$module::v1::$response> for Receipt {
            fn from(reply: $module::v1::$response) -> Self { reply.partial_success.map_or_default(|partial| Self { rejected: partial.$rejected, error_message: partial.error_message }) }
        })+
    };
}

signals!(
    metrics: Metrics("METRICS", metrics_service_client::MetricsServiceClient, ExportMetricsServiceRequest, ExportMetricsServiceResponse, rejected_data_points),
    logs: Logs("LOGS", logs_service_client::LogsServiceClient, ExportLogsServiceRequest, ExportLogsServiceResponse, rejected_log_records),
    trace: Traces("TRACES", trace_service_client::TraceServiceClient, ExportTraceServiceRequest, ExportTraceServiceResponse, rejected_spans),
);

impl Batch {
    #[must_use]
    pub fn is_empty(&self) -> bool { self.cardinality() == 0 }

    pub(super) fn cardinality(&self) -> usize {
        match self {
            Self::Metrics(_) => self.metric_data().map(|data| metrics_data!(data, series => series.data_points.len())).sum(),
            Self::Logs(_) => self.logs().count(),
            Self::Traces(_) => self.spans().count(),
        }
    }
}

// --- [SETTINGS] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, strum::Display, strum::EnumString)]
#[strum(ascii_case_insensitive, parse_err_ty = InvalidSetting, parse_err_fn = invalid)]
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

impl From<Destination> for Exporters {
    fn from(base: Destination) -> Self { Self { base: Some(base), signals: BTreeMap::new() } }
}

impl Exporters {
    pub fn variables(&self) -> impl Iterator<Item = (&'static str, String)> {
        let shared = self.base.as_ref().and_then(|base| base.protocol).unwrap_or_default();
        let base = [("OTEL_EXPORTER_OTLP_ENDPOINT", self.base.as_ref().map(|base| base.endpoint.to_string())), ("OTEL_EXPORTER_OTLP_PROTOCOL", Some(shared.to_string()))];
        let signals = self.signals.iter().flat_map(|(signal, target)| signal.names().into_iter().zip([Some(target.endpoint.to_string()), target.protocol.map(|value| value.to_string())]));
        base.into_iter().chain(signals).filter_map(|(name, value)| Some((name, value?)))
    }
}

#[derive(Clone)]
pub struct Collector {
    client: Client,
    variables: BTreeMap<String, OsString>,
    headers: HeaderMap,
    timeout: Duration,
    routes: Arc<Routes>,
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

impl fmt::Debug for Collector {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_struct("Collector").finish_non_exhaustive() }
}

impl Collector {
    #[must_use]
    pub fn new(client: Client, exporters: impl Into<Exporters>, headers: HeaderMap, timeout: Duration) -> Self {
        let variables = exporters.into().variables().map(|(name, value)| (name.to_owned(), value.into())).collect();
        Self { client, variables, headers, timeout, routes: Arc::default() }
    }

    pub fn from_env(default: Exporters) -> Result<Self, ExportFailure> {
        let agent = (USER_AGENT, HeaderValue::from_static(concat!(env!("CARGO_PKG_NAME"), "-rust/", env!("CARGO_PKG_VERSION"))));
        let mut collector = Self::new(connect(None, None)?, default, HeaderMap::from_iter([agent]), Duration::from_secs(10));
        collector.variables.extend(env::vars_os().filter_map(|(name, value)| {
            let name = name.into_string().ok()?;
            (name.starts_with("OTEL_EXPORTER_OTLP_") && !value.is_empty()).then_some((name, value))
        }));
        Ok(collector)
    }

    pub async fn send(&self, batch: &Batch) -> Result<Delivery, ExportFailure> {
        match batch.cardinality() {
            0 => Ok(Delivery::Accepted { warning: None }),
            sent => {
                let route = batch.signal().cached(&self.routes).get_or_try_init(async || self.resolve(batch.signal())).await?;
                let started = Instant::now();
                let attempts = (|| route.attempt(batch)).retry(ExponentialBuilder::default().with_jitter().without_max_times()).adjust(|failure, planned| {
                    let delay = planned?.max(failure.retry_after()?);
                    (started.elapsed().saturating_add(delay) < route.limit).then_some(delay)
                });
                let Receipt { rejected, error_message: reason } = timeout(route.limit, attempts).await??;
                match u64::try_from(rejected) {
                    Ok(0) => Ok(Delivery::Accepted { warning: Some(reason).filter(|warning| !warning.is_empty()) }),
                    Ok(records) if records <= sent as u64 => Ok(Delivery::Rejected { records, reason }),
                    Ok(_) | Err(_) => Err(ExportFailure::Count { reported: rejected, sent }),
                }
            }
        }
    }

    fn setting<Value>(&self, signal: Signal, key: &str, read: impl FnOnce(Option<&str>) -> Result<Value, InvalidSetting>) -> Result<Value, ExportFailure> {
        let own = format!("OTEL_EXPORTER_OTLP_{}_{key}", signal.to_string().to_ascii_uppercase());
        let name = if self.variables.contains_key(&own) { own } else { format!("OTEL_EXPORTER_OTLP_{key}") };
        let text = self.variables.get(&name).map(|text| text.to_str().ok_or_else(|| invalid(&text.display().to_string()))).transpose();
        text.and_then(read).map_err(|source| ExportFailure::Setting { name, source })
    }

    fn resolve(&self, signal: Signal) -> Result<Route, ExportFailure> {
        let limit = self.setting(signal, "TIMEOUT", |text| Ok(text.map(str::parse).transpose()?.map_or(self.timeout, Duration::from_millis)))?;
        let compression = self.setting(signal, "COMPRESSION", |text| match text.map(str::to_ascii_lowercase).as_deref() {
            None | Some("none") => Ok(None),
            Some("gzip") => Ok(Some(CompressionEncoding::Gzip)),
            Some(other) => Err(invalid(other)),
        })?;
        let mut headers = self.headers.clone();
        headers.extend(self.setting(signal, "HEADERS", |text| parse_headers(text.unwrap_or_default()))?);
        let file = |key| self.setting(signal, key, |path| Ok(path.map(fs_err::read).transpose()?));
        let authority = file("CERTIFICATE")?;
        let scoped = |key: &str| format!("OTEL_EXPORTER_OTLP_{}_{key}", signal.to_string().to_ascii_uppercase());
        let missing = |present: &str, absent: &str| ExportFailure::Setting {
            name: if self.variables.contains_key(&scoped(present)) { scoped(absent) } else { format!("OTEL_EXPORTER_OTLP_{absent}") },
            source: invalid(&format!("required with {present}")),
        };
        let identity = match (file("CLIENT_CERTIFICATE")?, file("CLIENT_KEY")?) {
            (None, None) => None,
            (Some(certificate), Some(key)) => Some((certificate, key)),
            (Some(_), None) => return Err(missing("CLIENT_CERTIFICATE", "CLIENT_KEY")),
            (None, Some(_)) => return Err(missing("CLIENT_KEY", "CLIENT_CERTIFICATE")),
        };
        let mut http = |encoding: Encoding| {
            let url = self.setting(signal, "ENDPOINT", |text| {
                let text = text.unwrap_or("http://localhost:4318");
                let mut url = Some(text.parse::<Url>()?).filter(|url| matches!(url.scheme(), "http" | "https")).ok_or_else(|| invalid(text))?;
                (!self.variables.contains_key(signal.names()[0])).then(|| url.set_path(&format!("{}/v1/{signal}", url.path().trim_end_matches('/'))));
                Ok(url)
            })?;
            headers.insert(CONTENT_TYPE, HeaderValue::from_static(encoding.content_type()));
            match compression {
                Some(_) => headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip")),
                None => headers.remove(CONTENT_ENCODING),
            };
            let combined = identity.as_ref().map(|(certificate, key)| [certificate.as_slice(), key.as_slice()].join(&b'\n'));
            let client = if authority.is_some() || combined.is_some() { connect(authority.as_deref(), combined.as_deref())? } else { self.client.clone() };
            Ok::<_, ExportFailure>(Transport::Http { client, url, encoding })
        };
        let transport = match self.setting(signal, "PROTOCOL", |text| text.map_or(Ok(Protocol::default()), str::parse))? {
            Protocol::HttpProtobuf => http(Encoding::Protobuf)?,
            Protocol::HttpJson => http(Encoding::Json)?,
            Protocol::Grpc => {
                let scheme = self.setting(signal, "INSECURE", |text| match text.map(str::to_ascii_lowercase).as_deref() {
                    Some("true") => Ok("http"),
                    None | Some("false") => Ok("https"),
                    Some(other) => Err(invalid(other)),
                })?;
                let target = self.setting(signal, "ENDPOINT", |text| {
                    let target = Endpoint::from_shared(text.unwrap_or("http://localhost:4317").to_owned())?;
                    Ok(if target.uri().scheme().is_some() { target } else { Endpoint::from_shared(format!("{scheme}://{}", target.uri()))? })
                })?;
                let roots = ClientTlsConfig::new().with_enabled_roots().ca_certificates(authority.map(Certificate::from_pem));
                let tls = identity.into_iter().fold(roots, |tls, (certificate, key)| tls.identity(Identity::from_pem_vec(certificate, key)));
                Transport::Grpc(if target.uri().scheme_str() == Some("https") { target.tls_config(tls)? } else { target }.connect_lazy())
            }
        };
        Ok(Route { transport, headers, limit: if limit.is_zero() { Duration::MAX } else { limit }, compression })
    }
}

fn connect(authority: Option<&[u8]>, identity: Option<&[u8]>) -> reqwest::Result<Client> {
    let roots = authority.map(reqwest::Certificate::from_pem_bundle).transpose()?.unwrap_or_default();
    let identity = identity.map(reqwest::Identity::from_pem).transpose()?;
    identity.into_iter().fold(Client::builder().redirect(reqwest::redirect::Policy::none()).tls_certs_merge(roots), ClientBuilder::identity).build()
}

fn invalid(text: &str) -> InvalidSetting { InvalidSetting::Value(text.to_owned()) }

fn parse_headers(text: &str) -> Result<HeaderMap, InvalidSetting> {
    let header = |(key, value): (&str, &str)| {
        let mut value = HeaderValue::try_from(percent_decode_str(value.trim()).collect::<Vec<_>>()).ok()?;
        value.set_sensitive(true);
        Some((key.trim().parse::<HeaderName>().ok()?, value))
    };
    let pairs = text.split(',').filter(|pair| !pair.trim().is_empty());
    pairs.map(|pair| pair.split_once('=').and_then(header).ok_or_else(|| invalid(pair.split('=').next().unwrap_or(pair)))).collect()
}

// --- [DELIVERY] ------------------------------------------------------------------------

#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
pub enum Delivery {
    Accepted { warning: Option<String> },
    Rejected { records: u64, reason: String },
}

#[derive(Clone, Copy, strum::EnumString, strum::IntoStaticStr)]
#[strum(ascii_case_insensitive, const_into_str)]
pub(crate) enum Encoding {
    #[strum(serialize = "application/x-protobuf")]
    Protobuf,
    #[strum(serialize = "application/json")]
    Json,
}

impl Encoding {
    pub(crate) fn from_content_type(value: &str) -> Option<Self> { value.split(';').next()?.trim().parse().ok() }

    pub(crate) const fn content_type(self) -> &'static str { self.into_str() }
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

impl Route {
    async fn attempt(&self, batch: &Batch) -> Result<Receipt, ExportFailure> {
        let sendable = |bytes| (bytes <= REQUEST_LIMIT).ok_or(ExportFailure::Size { direction: "request", limit: REQUEST_LIMIT });
        match &self.transport {
            Transport::Grpc(channel) => sendable(batch.encoded_len()).map(|()| batch.call(channel.clone(), self))?.await,
            Transport::Http { client, url, encoding } => {
                let plain = batch.body(*encoding)?;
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
                let reply = reply.map_err(|error| error.downcast::<reqwest::Error>().map_or(ExportFailure::Size { direction: "response", limit: RESPONSE_LIMIT }, |error| error.without_url().into()));
                let media = headers.get(CONTENT_TYPE).and_then(|media| Encoding::from_content_type(media.to_str().ok()?));
                match (status.is_success(), reply, media) {
                    (false, reply, media) =>
                        Err(ExportFailure::Status { status, retry_after: headers.get(RETRY_AFTER).and_then(interval), message: reply.ok().and_then(|reply| explanation(&reply, media)) }),
                    (true, Err(error), _) => Err(error),
                    (true, Ok(reply), _) if reply.is_empty() => Ok(Receipt::default()),
                    (true, Ok(reply), Some(Encoding::Protobuf)) => Ok(batch.signal().receipt(&reply)?),
                    (true, Ok(reply), Some(Encoding::Json)) => Ok(decode_json::<Reply>(&reply)?.partial_success.unwrap_or_default()),
                    (true, Ok(_), None) => Err(ExportFailure::ContentType { actual: headers.get(CONTENT_TYPE).cloned(), expected: encoding.content_type() }),
                }
            }
        }
    }
}

fn interval(value: &HeaderValue) -> Option<Duration> {
    let text = value.to_str().ok()?.trim();
    text.parse().ok().map(Duration::from_secs).or_else(|| Duration::try_from(rfc2822::parse(text).ok()?.timestamp().duration_since(Timestamp::now())).ok())
}

fn explanation(body: &[u8], media: Option<Encoding>) -> Option<String> {
    let text = || str::from_utf8(body).ok().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned);
    let json = || decode_json::<serde_json::Value>(body).ok().and_then(|value| value.get("message")?.as_str().map(str::to_owned)).filter(|message| !message.is_empty());
    let protobuf = || tonic_types::Status::decode(body).map(|status| (!status.message.is_empty()).then_some(status.message));
    match media {
        Some(Encoding::Protobuf) => protobuf().unwrap_or_else(|_| text()),
        Some(Encoding::Json) => json().or_else(text),
        None => protobuf().ok().flatten().or_else(json).or_else(text),
    }
}

#[must_use]
pub fn unix_nanos(time: Timestamp) -> Option<u64> { u64::try_from(time.as_nanosecond()).ok().filter(|&nanos| nanos != 0) }
