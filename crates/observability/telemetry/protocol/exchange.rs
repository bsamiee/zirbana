use std::{borrow::Cow, io};

use flate2::Compression;
use flate2::bufread::{GzEncoder, MultiGzDecoder};
use http::header::{CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderName};
use jiff::Timestamp;
use prost::{Message, bytes::Bytes};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, PickFirst, serde_as};
use strum::VariantArray;
use uuid::Uuid;

use super::encoding::{read, read_json};
use crate::{Batch, Protocol, Signal};

// --- [VALUES] --------------------------------------------------------------------------

const PROVENANCE: HeaderName = HeaderName::from_static("otlp-provenance");
pub(crate) const STORE_ID: HeaderName = HeaderName::from_static("otlp-store-id");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Payload {
    pub signal: Signal,
    pub protobuf: Bytes,
    pub provenance: Provenance,
}

impl From<&Batch> for Payload {
    fn from(batch: &Batch) -> Self { Self { signal: batch.signal(), protobuf: batch.to_protobuf().into(), provenance: Provenance::default() } }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Acceptance {
    pub store: Option<Uuid>,
    pub rejected: u64,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub id: Uuid,
    pub recorded: Timestamp,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    pub identity: Option<Identity>,
    pub history: Option<Timestamp>,
}

impl Provenance {
    #[cfg(feature = "receive")]
    pub(crate) fn read(headers: &HeaderMap) -> Result<Self, String> {
        headers.get(PROVENANCE).map_or(Ok(Self::default()), |stated| read_json(stated.as_bytes()).map_err(|error| format!("{PROVENANCE}: {error}")))
    }

    #[cfg(feature = "export")]
    pub(crate) fn write(self, headers: &mut HeaderMap) {
        let stated = Some(self).filter(|stated| *stated != Self::default()).and_then(|stated| serde_json::to_string(&stated).ok());
        headers.extend(stated.and_then(|text| Some((PROVENANCE, http::HeaderValue::try_from(text).ok()?))));
    }
}

#[derive(PartialEq, Message, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ExportResponse {
    #[prost(message, optional, tag = "1")]
    pub(crate) partial_success: Option<PartialSuccess>,
}

#[serde_as]
#[derive(PartialEq, Message, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct PartialSuccess {
    #[prost(int64, tag = "1")]
    #[serde_as(as = "PickFirst<(_, DisplayFromStr)>")]
    #[serde(rename = "rejectedDataPoints", alias = "rejectedLogRecords", alias = "rejectedSpans")]
    pub(crate) rejected: i64,
    #[prost(string, tag = "2")]
    pub(crate) error_message: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Protocol {
    pub(crate) const PREFIX_BYTES: usize = 5;

    // --- [HEADERS]

    pub(crate) fn from_headers(headers: &HeaderMap) -> Option<Self> {
        let media = headers.get(CONTENT_TYPE)?.to_str().ok()?.split([';', '+']).next()?.trim();
        Self::VARIANTS.iter().copied().find(|protocol| media.eq_ignore_ascii_case(protocol.content_type()))
    }

    pub(crate) const fn encoding(self) -> HeaderName {
        match self {
            Self::Grpc => HeaderName::from_static("grpc-encoding"),
            Self::HttpProtobuf | Self::HttpJson => CONTENT_ENCODING,
        }
    }

    pub(crate) fn path(self, signal: Signal) -> Cow<'static, str> {
        match (self, signal) {
            (Self::HttpProtobuf | Self::HttpJson, _) => format!("/v1/{signal}").into(),
            (Self::Grpc, Signal::Metrics) => "/opentelemetry.proto.collector.metrics.v1.MetricsService/Export".into(),
            (Self::Grpc, Signal::Logs) => "/opentelemetry.proto.collector.logs.v1.LogsService/Export".into(),
            (Self::Grpc, Signal::Traces) => "/opentelemetry.proto.collector.trace.v1.TraceService/Export".into(),
        }
    }

    // --- [BODIES]

    pub(crate) fn pack(self, message: Bytes, is_compressed: bool) -> io::Result<Bytes> {
        let message = if is_compressed { read(GzEncoder::new(&*message, Compression::default()))?.into() } else { message };
        match self {
            Self::Grpc => {
                let length = u32::try_from(message.len()).map_err(io::Error::other)?;
                Ok([&[u8::from(is_compressed)][..], &length.to_be_bytes(), &message].concat().into())
            }
            Self::HttpProtobuf | Self::HttpJson => Ok(message),
        }
    }

    pub(crate) fn unpack(self, body: Bytes, is_compressed: bool, limit: u64) -> io::Result<Option<Bytes>> {
        let (is_compressed, message) = match self {
            Self::Grpc => {
                let framed = body.split_first_chunk::<{ Self::PREFIX_BYTES }>().filter(|&(&[_, length @ ..], message)| message.len() == u32::from_be_bytes(length) as usize);
                let (&[flag, ..], message) = framed.ok_or_else(|| io::Error::other("expected one gRPC message"))?;
                (flag == 1, body.slice_ref(message))
            }
            Self::HttpProtobuf | Self::HttpJson => (is_compressed, body),
        };
        let message = if is_compressed { read(io::Read::take(MultiGzDecoder::new(&*message), limit.saturating_add(1)))?.into() } else { message };
        Ok((message.len() as u64 <= limit).then_some(message))
    }
}
