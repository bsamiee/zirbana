use core::error::Error;

use futures::{StreamExt, TryStreamExt};
use http_body_util::BodyExt;
use prost::Message;
use prost::bytes::{Buf, BufMut, Bytes};
use reqwest::header::{CONTENT_TYPE, HeaderMap};
use serde::Deserialize;
use serde_with::{DisplayFromStr, PickFirst, serde_as};
use strum::VariantArray;
use tonic::codec::{CompressionEncoding, DecodeBuf, Decoder, EncodeBuf, Encoder, Streaming};
use tonic::{Code, Status};

use crate::{Protocol, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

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

pub(crate) struct GrpcBytesCodec;

impl Encoder for GrpcBytesCodec {
    type Error = Status;
    type Item = Bytes;

    fn encode(&mut self, message: Bytes, frame: &mut EncodeBuf<'_>) -> Result<(), Status> {
        frame.put(message);
        Ok(())
    }
}

impl Decoder for GrpcBytesCodec {
    type Error = Status;
    type Item = Bytes;

    fn decode(&mut self, message: &mut DecodeBuf<'_>) -> Result<Option<Bytes>, Status> { Ok(Some(message.copy_to_bytes(message.remaining()))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Protocol {
    pub(crate) fn from_headers(headers: &HeaderMap) -> Option<Self> {
        let media = headers.get(CONTENT_TYPE)?.to_str().ok()?.split([';', '+']).next()?.trim();
        Self::VARIANTS.iter().copied().find(|protocol| media.eq_ignore_ascii_case(protocol.content_type()))
    }
}

impl Signal {
    pub(crate) const fn grpc_path(self) -> &'static str {
        match self {
            Self::Metrics => "/opentelemetry.proto.collector.metrics.v1.MetricsService/Export",
            Self::Logs => "/opentelemetry.proto.collector.logs.v1.LogsService/Export",
            Self::Traces => "/opentelemetry.proto.collector.trace.v1.TraceService/Export",
        }
    }
}

pub(crate) async fn decode_grpc_message(
    body: impl BodyExt<Error: Into<Box<dyn Error + Send + Sync>>> + Send + 'static,
    coding: Option<CompressionEncoding>,
    limit: usize,
) -> Result<Bytes, Option<Status>> {
    let messages = Streaming::new_request(GrpcBytesCodec, body, coding, Some(limit)).take(2).try_collect::<Vec<_>>().await;
    let messages = messages.map_err(|status| (!matches!(status.code(), Code::OutOfRange | Code::ResourceExhausted)).then_some(status))?;
    <[Bytes; 1]>::try_from(messages).map(|[message]| message).map_err(|_| Some(Status::invalid_argument("Expected one message")))
}
