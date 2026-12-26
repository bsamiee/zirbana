#[cfg(feature = "signals")]
#[cfg(feature = "export")]
use futures::{StreamExt, TryStreamExt};
#[cfg(feature = "export")]
use http_body_util::BodyExt;
#[cfg(feature = "signals")]
use prost::Message;
#[cfg(feature = "export")]
use prost::bytes::{Buf, BufMut, Bytes};
#[cfg(feature = "export")]
use reqwest::header::{CONTENT_TYPE, HeaderMap};
#[cfg(feature = "signals")]
use serde::de::DeserializeOwned;
#[cfg(feature = "signals")]
use serde::ser::Error;
use serde::{Deserialize, Serialize};
#[cfg(feature = "export")]
use serde_with::{DisplayFromStr, PickFirst, serde_as};
#[cfg(feature = "export")]
use strum::VariantArray;
#[cfg(feature = "export")]
use tonic::codec::{CompressionEncoding, DecodeBuf, Decoder, EncodeBuf, Encoder, Streaming};
#[cfg(feature = "export")]
use tonic::{Code, Status};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, strum::Display, strum::EnumString, strum::VariantArray)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "OtlpProtocol"))]
#[strum(ascii_case_insensitive)]
pub enum Protocol {
    #[serde(rename = "grpc")]
    #[strum(serialize = "grpc")]
    Grpc,
    #[default]
    #[serde(rename = "http/protobuf")]
    #[strum(serialize = "http/protobuf")]
    HttpProtobuf,
    #[serde(rename = "http/json")]
    #[strum(serialize = "http/json")]
    HttpJson,
}

impl Protocol {
    #[cfg(feature = "signals")]
    pub(crate) fn encode(self, message: &(impl Message + Serialize)) -> serde_json::Result<Vec<u8>> {
        match self {
            Self::Grpc | Self::HttpProtobuf => Ok(message.encode_to_vec()),
            Self::HttpJson => serde_json::to_vec(&proto_json(ciborium::Value::serialized(message).map_err(serde_json::Error::custom)?)),
        }
    }

    #[cfg(feature = "signals")]
    pub(crate) fn decode<Decoded: Message + Default + DeserializeOwned>(self, bytes: &[u8]) -> Result<Decoded, Box<dyn core::error::Error + Send + Sync>> {
        match self {
            Self::Grpc | Self::HttpProtobuf => Ok(Decoded::decode(bytes)?),
            Self::HttpJson => {
                let has_spelled = str::from_utf8(bytes).is_ok_and(|text| text.contains("\"NaN\"") || text.contains("Infinity\""));
                let numbered = has_spelled.then(|| read_json(bytes).ok().and_then(|message| from_proto_json(message, "").deserialized().ok())).flatten();
                Ok(numbered.map_or_else(|| read_json(bytes), Ok)?)
            }
        }
    }

    #[cfg(feature = "export")]
    pub(crate) const fn content_type(self) -> &'static str {
        match self {
            Self::Grpc => "application/grpc",
            Self::HttpProtobuf => "application/x-protobuf",
            Self::HttpJson => "application/json",
        }
    }

    #[cfg(feature = "export")]
    pub(crate) fn from_headers(headers: &HeaderMap) -> Option<Self> {
        let media = headers.get(CONTENT_TYPE)?.to_str().ok()?.split([';', '+']).next()?.trim();
        Self::VARIANTS.iter().copied().find(|protocol| media.eq_ignore_ascii_case(protocol.content_type()))
    }
}

#[cfg(feature = "export")]
#[derive(PartialEq, Message, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ExportResponse {
    #[prost(message, optional, tag = "1")]
    pub(crate) partial_success: Option<PartialSuccess>,
}

#[cfg(feature = "export")]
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

#[cfg(feature = "export")]
pub(crate) struct GrpcBytesCodec;

#[cfg(feature = "export")]
impl Encoder for GrpcBytesCodec {
    type Error = Status;
    type Item = Bytes;

    fn encode(&mut self, message: Bytes, frame: &mut EncodeBuf<'_>) -> Result<(), Status> {
        frame.put(message);
        Ok(())
    }
}

#[cfg(feature = "export")]
impl Decoder for GrpcBytesCodec {
    type Error = Status;
    type Item = Bytes;

    fn decode(&mut self, message: &mut DecodeBuf<'_>) -> Result<Option<Bytes>, Status> { Ok(Some(message.copy_to_bytes(message.remaining()))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(feature = "signals")]
pub(crate) fn read_json<T: DeserializeOwned>(text: &[u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    let mut json = serde_json::Deserializer::from_slice(text);
    serde_path_to_error::deserialize(&mut json).and_then(|value| json.end().map(|()| value).map_err(|source| serde_path_to_error::Error::new(serde_path_to_error::Track::new().path(), source)))
}

#[cfg(feature = "signals")]
fn proto_json(message: ciborium::Value) -> serde_json::Value {
    match message {
        ciborium::Value::Map(members) => members.into_iter().filter(|(_, member)| !member.is_null()).filter_map(|(name, member)| Some((name.into_text().ok()?, proto_json(member)))).collect(),
        ciborium::Value::Array(items) => items.into_iter().map(proto_json).collect(),
        ciborium::Value::Text(text) => text.into(),
        ciborium::Value::Bool(flag) => flag.into(),
        ciborium::Value::Integer(number) => serde_json::Number::from_i128(number.into()).into(),
        ciborium::Value::Float(number) => serde_json::Number::from_f64(number).map_or_else(|| spelled(number).into(), Into::into),
        _ => serde_json::Value::Null,
    }
}

#[cfg(feature = "signals")]
fn from_proto_json(message: ciborium::Value, name: &str) -> ciborium::Value {
    match message {
        ciborium::Value::Map(members) => members.into_iter().map(|(key, member)| (key.clone(), from_proto_json(member, key.as_text().unwrap_or_default()))).collect::<Vec<_>>().into(),
        ciborium::Value::Array(items) => items.into_iter().map(|item| from_proto_json(item, name)).collect::<Vec<_>>().into(),
        scalar if matches!(name, "asDouble" | "doubleValue" | "explicitBounds" | "max" | "min" | "quantile" | "sum" | "value" | "zeroThreshold") => {
            let number = match &scalar {
                ciborium::Value::Text(text) => [f64::NAN, f64::INFINITY, f64::NEG_INFINITY].into_iter().find(|number| spelled(*number) == text),
                ciborium::Value::Integer(whole) => i128::from(*whole).to_string().parse().ok(),
                _ => None,
            };
            number.map_or(scalar, Into::into)
        }
        other => other,
    }
}

#[cfg(feature = "signals")]
const fn spelled(number: f64) -> &'static str {
    match number {
        f64::INFINITY => "Infinity",
        f64::NEG_INFINITY => "-Infinity",
        _ => "NaN",
    }
}

#[cfg(feature = "export")]
pub(crate) async fn decode_grpc_message(
    body: impl BodyExt<Error: Into<Box<dyn core::error::Error + Send + Sync>>> + Send + 'static,
    coding: Option<CompressionEncoding>,
    limit: usize,
) -> Result<Bytes, Option<Status>> {
    let messages = Streaming::new_request(GrpcBytesCodec, body, coding, Some(limit)).take(2).try_collect::<Vec<_>>().await;
    let messages = messages.map_err(|status| (!matches!(status.code(), Code::OutOfRange | Code::ResourceExhausted)).then_some(status))?;
    <[Bytes; 1]>::try_from(messages).map(|[message]| message).map_err(|_| Some(Status::invalid_argument("Expected one message")))
}
