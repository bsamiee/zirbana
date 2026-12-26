use core::num::NonZero;
use std::borrow::Cow;

use bytes::BytesMut;
use futures::{Stream, StreamExt};
use jsonrpsee_types::error::{OVERSIZED_RESPONSE_CODE, OVERSIZED_RESPONSE_MSG};
use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned, Id, InvalidRequest, Request, Response, ResponsePayload, TwoPointZero};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::value::{RawValue, to_raw_value};
use tokio_util::codec::{Decoder, Encoder, LinesCodec, LinesCodecError};

use crate::{Handle, LeaseError, LeaseKey, Refusal, ReleaseMode};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const DEFAULT_FRAME_LIMIT: NonZero<usize> = NonZero::new(1 << 20).unwrap();
pub(crate) const DEFAULT_MAX_PENDING: NonZero<usize> = NonZero::new(1 << 10).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, strum::EnumString, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub(crate) enum Method {
    Hold,
    Renew,
    Release,
    Status,
    Ping,
    #[strum(serialize = "fixture")]
    Acquire,
    #[strum(serialize = "$/cancel")]
    Cancel,
}

#[derive(Deserialize)]
pub(crate) struct Incoming<'line> {
    #[serde(rename = "jsonrpc")]
    _version: TwoPointZero,
    #[serde(borrow, default, with = "serde_with::rust::unwrap_or_skip")]
    pub(crate) id: Option<Id<'line>>,
    #[serde(borrow)]
    pub(crate) method: Cow<'line, str>,
    #[serde(borrow, default)]
    pub(crate) params: Option<&'line RawValue>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Hold {
    pub(crate) key: LeaseKey,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ttl_ms: Option<NonZero<u64>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReleaseShared {
    pub(crate) key: LeaseKey,
    #[serde(default)]
    pub(crate) mode: ReleaseMode,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReleaseExclusive {
    pub(crate) handle: Handle,
}

#[derive(Debug)]
pub(crate) struct Frame(LinesCodec);

impl Frame {
    pub(crate) fn new(limit: NonZero<usize>) -> Self { Self(LinesCodec::new_with_max_length(limit.get())) }

    fn refused(&self, error: &LinesCodecError) -> LeaseError {
        match error {
            LinesCodecError::MaxLineLengthExceeded => LeaseError::Oversized { limit: self.0.max_length() },
            LinesCodecError::Io(_) => LeaseError::protocol("a frame that is not UTF-8"),
        }
    }
}

impl Decoder for Frame {
    type Item = Result<String, LeaseError>;
    type Error = LeaseError;

    fn decode(&mut self, buffer: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> { Ok(self.0.decode(buffer).map_err(|error| self.refused(&error)).transpose()) }

    fn decode_eof(&mut self, buffer: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> { Ok(self.0.decode_eof(buffer).map_err(|error| self.refused(&error)).transpose()) }
}

impl Encoder<String> for Frame {
    type Error = LeaseError;

    fn encode(&mut self, frame: String, buffer: &mut BytesMut) -> Result<(), Self::Error> { self.0.encode(frame, buffer).map_err(|error| self.refused(&error)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

pub(crate) fn request(id: u64, method: Method, params: Option<&impl Serialize>) -> Result<String, LeaseError> {
    let params = params.map(to_raw_value).transpose()?;
    Ok(serde_json::to_string(&Request::borrowed(method.into(), params.as_deref(), Id::Number(id)))?)
}

pub(crate) fn incoming(line: &Result<String, LeaseError>) -> Result<Incoming<'_>, (Id<'static>, ErrorObjectOwned)> {
    match line {
        Ok(text) => decode(text).map_err(|error| match error {
            LeaseError::Protocol { source: Some(source), .. } if source.is_data() =>
                (decode::<InvalidRequest<'_>>(text).map_or(Id::Null, |request| request.id.into_owned()), ErrorCode::InvalidRequest.into()),
            _ => (Id::Null, ErrorCode::ParseError.into()),
        }),
        Err(LeaseError::Oversized { .. }) => Err((Id::Null, ErrorCode::OversizedRequest.into())),
        Err(_) => Err((Id::Null, ErrorCode::ParseError.into())),
    }
}

pub(crate) fn params<'input, R>(raw: Option<&'input RawValue>, read: impl FnOnce(&'input [u8]) -> Result<R, String>) -> Result<R, ErrorObjectOwned> {
    read(raw.ok_or_else(|| invalid("."))?.get().as_bytes()).map_err(|path| invalid(&path))
}

pub(crate) fn fields<'input, R: Deserialize<'input>>(raw: Option<&'input RawValue>) -> Result<R, ErrorObjectOwned> {
    params(raw, |bytes| serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(bytes)).map_err(|error| error.path().to_string()))
}

// --- [RESPONSES]

pub(crate) fn success(id: &Id<'_>, value: &impl Serialize, limit: NonZero<usize>) -> Result<String, ErrorObjectOwned> {
    let frame = serde_json::to_string(&Response::new(ResponsePayload::success(value), id.clone())).map_err(internal)?;
    (frame.len() <= limit.get()).then_some(frame).ok_or_else(oversized)
}

pub(crate) fn response(id: &Id<'_>, answer: Result<String, ErrorObjectOwned>, limit: NonZero<usize>) -> Result<String, LeaseError> {
    answer.or_else(|error| {
        let encoded = |failure| serde_json::to_string(&Response::new(ResponsePayload::<()>::Error(failure), id.clone()));
        let frame = encoded(error)?;
        match frame.len() {
            size if size <= limit.get() => Ok(frame),
            _ => Ok(encoded(oversized())?),
        }
    })
}

fn oversized() -> ErrorObjectOwned { ErrorObject::borrowed(OVERSIZED_RESPONSE_CODE, OVERSIZED_RESPONSE_MSG, None) }

pub(crate) fn internal(error: impl core::fmt::Display) -> ErrorObjectOwned { ErrorObject::owned(ErrorCode::InternalError.code(), error.to_string(), None::<()>) }

pub(crate) fn cancelled() -> ErrorObjectOwned { ErrorObject::borrowed(-32800, "Request cancelled", None) }

pub(crate) fn invalid(path: &str) -> ErrorObjectOwned { ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some(path)) }

pub(crate) async fn answer<R: DeserializeOwned>(lines: &mut (impl Stream<Item = Result<Result<String, LeaseError>, LeaseError>> + Unpin)) -> Result<(Id<'static>, Result<R, LeaseError>), LeaseError> {
    let line = lines.next().await.ok_or(LeaseError::Closed)?.flatten()?;
    let Response { jsonrpc, id, payload, .. } = decode::<Response<'_, &RawValue>>(&line)?;
    jsonrpc.ok_or_else(|| LeaseError::protocol("a response with no protocol version"))?;
    let reply = match payload {
        ResponsePayload::Success(raw) => decode(raw.get()),
        ResponsePayload::Error(error) => Err(LeaseError::Refused(Refusal { code: error.code(), message: error.message().to_owned(), data: error.data().map(|raw| raw.get().to_owned()) })),
    };
    match (id, reply) {
        (Id::Null, Err(refused)) => Err(refused),
        (id, reply) => Ok((id.into_owned(), reply)),
    }
}

fn decode<'input, R: Deserialize<'input>>(message: &'input str) -> Result<R, LeaseError> {
    let mut input = serde_json::Deserializer::from_str(message);
    let decoded = serde_path_to_error::deserialize(&mut input)
        .map_err(|error| LeaseError::Protocol { found: format!("a message that does not decode at `{}`", error.path()), source: Some(error.into_inner()) })?;
    input.end().map(|()| decoded).map_err(|source| LeaseError::Protocol { found: "more than one message on a line".to_owned(), source: Some(source) })
}
