use core::future::ready;
use core::num::NonZero;
use std::borrow::Cow;
use std::error::Report;

use bytes::BytesMut;
use futures::{Stream, StreamExt};
use jsonrpsee_types::error::{OVERSIZED_RESPONSE_CODE, OVERSIZED_RESPONSE_MSG};
use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned, Id, InvalidRequest, Request, Response, ResponsePayload, TwoPointZero};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use tokio_util::codec::{Decoder, Encoder, LinesCodec, LinesCodecError};

use crate::{LeaseError, Refusal};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const FRAME_LIMIT: NonZero<usize> = NonZero::<usize>::MIN.saturating_add((1 << 20) - 1);
pub(crate) const PENDING: NonZero<usize> = NonZero::<usize>::MIN.saturating_add(15);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, strum::EnumString, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub(crate) enum Method {
    Hold,
    Renew,
    Release,
    Status,
    Ping,
    Fixture,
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

pub(crate) fn request(id: u64, method: Method, params: Option<&impl Serialize>, limit: NonZero<usize>) -> Result<String, LeaseError> {
    let params = params.map(to_raw_value).transpose()?;
    encode(&Request::borrowed(method.into(), params.as_deref(), Id::Number(id)), limit)
}

pub(crate) fn incoming(line: &Result<String, LeaseError>) -> Result<Incoming<'_>, (Id<'static>, ErrorObjectOwned)> {
    let refused = |code: ErrorCode| (Id::Null, ErrorObject::from(code));
    let line = line.as_ref().map_err(|error| match error {
        LeaseError::Oversized { .. } => refused(ErrorCode::OversizedRequest),
        _ => refused(ErrorCode::ParseError),
    })?;
    object(line).ok_or_else(|| match decode::<IgnoredAny>(line) {
        Ok(_) => (object::<InvalidRequest<'_>>(line).map_or(Id::Null, |request| request.id.into_owned()), ErrorCode::InvalidRequest.into()),
        Err(_) => refused(ErrorCode::ParseError),
    })
}

fn object<'input, R: Deserialize<'input>>(text: &'input str) -> Option<R> { Some(text).filter(|text| text.trim_ascii_start().starts_with('{')).and_then(|text| decode(text).ok()) }

pub(crate) fn params<'input, R>(raw: Option<&'input RawValue>, read: impl FnOnce(&'input [u8]) -> Result<R, String>) -> Result<R, ErrorObjectOwned> {
    let object = raw.map(RawValue::get).filter(|text| text.starts_with('{')).ok_or_else(|| invalid("."))?;
    read(object.as_bytes()).map_err(|path| invalid(&path))
}

pub(crate) fn fields<'input, R: Deserialize<'input>>(raw: Option<&'input RawValue>) -> Result<R, ErrorObjectOwned> {
    params(raw, |bytes| serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(bytes)).map_err(|error| error.path().to_string()))
}

// --- [RESPONSES]

pub(crate) fn success(id: &Id<'_>, value: &impl Serialize, limit: NonZero<usize>) -> Result<String, ErrorObjectOwned> {
    encode(&Response::new(ResponsePayload::success(value), id.clone()), limit).map_err(|error| match error {
        LeaseError::Oversized { .. } => ErrorObject::borrowed(OVERSIZED_RESPONSE_CODE, OVERSIZED_RESPONSE_MSG, None),
        other => internal(Report::new(other)),
    })
}

pub(crate) fn response(id: &Id<'_>, answer: Result<String, ErrorObjectOwned>, limit: NonZero<usize>) -> Result<String, LeaseError> {
    let refused = |request: &Id<'_>, cause: &ErrorObject<'_>| encode(&Response::new(ResponsePayload::<()>::error_borrowed(cause.borrow()), request.clone()), limit);
    answer.or_else(|error| {
        refused(id, &error).or_else(|unsent| {
            tracing::warn!(%id, %unsent, error = error.message(), "answered with an error code alone");
            let brief = ErrorCode::from(error.code()).into();
            refused(id, &brief).or_else(|_| refused(&Id::Null, &brief))
        })
    })
}

pub(crate) fn internal(error: impl core::fmt::Display) -> ErrorObjectOwned { ErrorObject::owned(ErrorCode::InternalError.code(), error.to_string(), None::<()>) }

pub(crate) fn cancelled() -> ErrorObjectOwned { ErrorObject::borrowed(-32800, "Request cancelled", None) }

pub(crate) fn invalid(path: &str) -> ErrorObjectOwned { ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some(path)) }

pub(crate) async fn answer<R: DeserializeOwned>(
    lines: &mut (impl Stream<Item = Result<Result<String, LeaseError>, LeaseError>> + Unpin),
    first: u64,
) -> Result<(Id<'static>, Result<R, LeaseError>), LeaseError> {
    lines
        .map(|line| line.flatten().and_then(|line| answered(&line)))
        .filter(|answer| ready(!matches!(answer, Ok((Id::Number(abandoned), _)) if *abandoned < first)))
        .next()
        .await
        .unwrap_or(Err(LeaseError::Closed))
}

fn answered<R: DeserializeOwned>(line: &str) -> Result<(Id<'static>, Result<R, LeaseError>), LeaseError> {
    let Response { jsonrpc, id, payload, .. } = decode::<Response<'_, &RawValue>>(line)?;
    jsonrpc.ok_or_else(|| LeaseError::protocol("a response with no protocol version"))?;
    let reply = match payload {
        ResponsePayload::Success(raw) => decode(raw.get()),
        ResponsePayload::Error(error) => Err(LeaseError::Refused(Refusal { code: error.code(), message: error.message().to_owned(), data: error.data().map(|raw| raw.get().to_owned()) })),
    };
    Ok((id.into_owned(), reply))
}

pub(crate) async fn answer_to<R: DeserializeOwned>(expected: &Id<'_>, lines: &mut (impl Stream<Item = Result<Result<String, LeaseError>, LeaseError>> + Unpin)) -> Result<R, LeaseError> {
    match answer(lines, 0).await? {
        (id, reply) if id == *expected => reply,
        (Id::Null, Err(error)) => Err(error),
        (id, _) => Err(LeaseError::protocol(format!("an answer to {id:?}, expected {expected:?}"))),
    }
}

// --- [ENCODING]

fn encode(value: &impl Serialize, limit: NonZero<usize>) -> Result<String, LeaseError> {
    let frame = serde_json::to_string(value)?;
    (frame.len() <= limit.get()).then_some(frame).ok_or(LeaseError::Oversized { limit: limit.get() })
}

fn decode<'input, R: Deserialize<'input>>(message: &'input str) -> Result<R, LeaseError> {
    let mut input = serde_json::Deserializer::from_str(message);
    let decoded = serde_path_to_error::deserialize(&mut input)
        .map_err(|error| LeaseError::Protocol { found: format!("a message that does not decode at `{}`", error.path()), source: Some(error.into_inner()) })?;
    input.end().map(|()| decoded).map_err(|source| LeaseError::Protocol { found: "more than one message on a line".to_owned(), source: Some(source) })
}
