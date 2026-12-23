use jiff::Timestamp;
use opentelemetry_proto::tonic::collector::{logs, metrics, trace};
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::resource::v1::Resource;
use prost::Message;
use serde::{Deserialize, Serialize};

// --- [TYPES] ---------------------------------------------------------------------------

macro_rules! signals {
    ($($module:ident: $signal:ident($request:ident)),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, strum::IntoStaticStr, strum::Display, strum::EnumString)]
        #[serde(rename_all = "snake_case")]
        #[strum(serialize_all = "snake_case")]
        pub enum Signal { $($signal),+ }

        #[derive(Debug, Clone, Serialize)]
        #[serde(tag = "signal", content = "data", rename_all = "snake_case")]
        pub enum Batch { $($signal($module::v1::$request)),+ }

        impl Batch {
            #[must_use]
            pub const fn signal(&self) -> Signal { match self { $(Self::$signal(_) => Signal::$signal),+ } }

            pub fn decode(signal: Signal, encoding: Encoding, bytes: &[u8]) -> Result<Self, DecodeError> {
                match (signal, encoding) {
                    $((Signal::$signal, Encoding::Protobuf) => Ok(Self::$signal(Message::decode(bytes)?)),
                    (Signal::$signal, Encoding::Json) => Ok(Self::$signal(decode_json(bytes)?)),)+
                }
            }

            pub fn encode(&self, encoding: Encoding) -> serde_json::Result<Vec<u8>> {
                match (self, encoding) {
                    $((Self::$signal(request), Encoding::Protobuf) => Ok(request.encode_to_vec()),
                    (Self::$signal(request), Encoding::Json) => serde_json::to_vec(request),)+
                }
            }

            #[must_use]
            pub fn encoded_len(&self) -> usize { match self { $(Self::$signal(request) => request.encoded_len()),+ } }
        }
    };
}

signals!(
    metrics: Metrics(ExportMetricsServiceRequest),
    logs: Logs(ExportLogsServiceRequest),
    trace: Traces(ExportTraceServiceRequest),
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumString, strum::IntoStaticStr)]
#[strum(ascii_case_insensitive, const_into_str)]
pub enum Encoding {
    #[strum(serialize = "application/x-protobuf")]
    Protobuf,
    #[strum(serialize = "application/json")]
    Json,
}

impl Encoding {
    #[must_use]
    pub fn from_content_type(value: &str) -> Option<Self> { value.split(';').next()?.trim().parse().ok() }

    #[must_use]
    pub const fn content_type(self) -> &'static str { self.into_str() }
}

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error(transparent)]
    Protobuf(#[from] prost::DecodeError),
    #[error(transparent)]
    Json(#[from] serde_path_to_error::Error<serde_json::Error>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! metrics_data {
    ($data:expr, $metric:ident => $common:expr) => {
$crate::signals::metrics_data!($data, $metric => $common, $common)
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

pub(crate) use metrics_data;

impl Batch {
    #[must_use]
    pub fn is_empty(&self) -> bool { self.record_count() == 0 }

    #[must_use]
    pub fn record_count(&self) -> usize {
        match self {
            Self::Metrics(_) => self.metric_data().map(|data| metrics_data!(data, series => series.data_points.len())).sum(),
            Self::Logs(_) => self.logs().count(),
            Self::Traces(_) => self.spans().count(),
        }
    }

    pub(crate) fn metric_data(&self) -> impl Iterator<Item = &Data> {
        match self {
            Self::Metrics(request) => request.resource_metrics.as_slice(),
            Self::Logs(_) | Self::Traces(_) => &[],
        }
        .iter()
        .flat_map(|group| &group.scope_metrics)
        .flat_map(|scope| &scope.metrics)
        .filter_map(|metric| metric.data.as_ref())
    }
}

pub(crate) fn attributes(resource: Option<&Resource>) -> &[KeyValue] { resource.map_or(&[], |resource| &resource.attributes) }

pub(crate) fn decode_json<'text, T: Deserialize<'text>>(text: &'text [u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    let mut json = serde_json::Deserializer::from_slice(text);
    serde_path_to_error::deserialize(&mut json).and_then(|value| json.end().map(|()| value).map_err(|source| serde_path_to_error::Error::new(serde_path_to_error::Track::new().path(), source)))
}

// --- [TIME]

#[must_use]
pub fn unix_nanos(time: Timestamp) -> Option<u64> { u64::try_from(time.as_nanosecond()).ok().filter(|&nanos| nanos != 0) }

#[must_use]
pub fn timestamp(nanos: u64) -> Option<Timestamp> { (nanos != 0).then(|| Timestamp::from_nanosecond(i128::from(nanos)).ok()).flatten() }
