use core::future::poll_fn;
use core::num::NonZero;
use core::task::Poll;
use std::borrow::Cow;
use std::error::Report;

use bytes::BytesMut;
use futures::{SinkExt, StreamExt};
use jsonrpsee_types::error::{OVERSIZED_RESPONSE_CODE, OVERSIZED_RESPONSE_MSG};
use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned, Id, InvalidRequest, Request, Response, ResponsePayload, TwoPointZero};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{Decoder, Encoder, Framed, LinesCodec, LinesCodecError};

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
    #[serde(borrow, default, deserialize_with = "present")]
    pub(crate) id: Option<Id<'line>>,
    #[serde(borrow)]
    pub(crate) method: Cow<'line, str>,
    #[serde(borrow, default)]
    pub(crate) params: Option<&'line RawValue>,
}

#[derive(Debug)]
struct Frame(LinesCodec);

impl Frame {
    fn received(&self, line: Result<Option<String>, LinesCodecError>) -> Option<Result<Box<RawValue>, LeaseError>> {
        let message = |text| RawValue::from_string(text).map_err(|source| LeaseError::Protocol { found: "a frame that is not JSON".to_owned(), source: Some(source) });
        line.map_err(|error| self.refused(&error)).transpose().map(|text| text.and_then(message))
    }

    fn refused(&self, error: &LinesCodecError) -> LeaseError {
        match error {
            LinesCodecError::MaxLineLengthExceeded => LeaseError::Oversized { limit: self.0.max_length() },
            LinesCodecError::Io(_) => LeaseError::protocol("a frame that is not UTF-8"),
        }
    }
}

impl Decoder for Frame {
    type Item = Result<Box<RawValue>, LeaseError>;
    type Error = LeaseError;

    fn decode(&mut self, buffer: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        let line = self.0.decode(buffer);
        Ok(self.received(line))
    }

    fn decode_eof(&mut self, buffer: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        let line = self.0.decode_eof(buffer);
        Ok(self.received(line))
    }
}

impl Encoder<String> for Frame {
    type Error = LeaseError;

    fn encode(&mut self, frame: String, buffer: &mut BytesMut) -> Result<(), Self::Error> { self.0.encode(frame, buffer).map_err(|error| self.refused(&error)) }
}

pub(crate) enum Step {
    Received(Result<Box<RawValue>, LeaseError>),
    Flushed,
    Closed,
}

#[derive(Debug)]
pub(crate) struct Channel<T> {
    stream: Framed<T, Frame>,
    unflushed: bool,
    next: u64,
}

impl<T> Channel<T> {
    pub(crate) fn new(transport: T, limit: NonZero<usize>, first: u64) -> Self {
        Self { stream: Framed::new(transport, Frame(LinesCodec::new_with_max_length(limit.get()))), unflushed: false, next: first }
    }

    pub(crate) const fn has_output(&self) -> bool { self.unflushed }

    pub(crate) fn is_congested(&self) -> bool { self.stream.write_buffer().len() >= self.stream.backpressure_boundary() }

    fn limit(&self) -> usize { self.stream.codec().0.max_length() }
}

impl<T: AsyncRead + Unpin> Channel<T> {
    pub(crate) async fn read(&mut self) -> Result<Box<RawValue>, LeaseError> { self.stream.next().await.ok_or(LeaseError::Closed)?? }

    pub(crate) async fn answer<R: DeserializeOwned>(&mut self, expected: &Id<'_>) -> Result<R, LeaseError> {
        match answer(&self.read().await?)? {
            (id, reply) if id == *expected => reply,
            (Id::Null, Err(error @ LeaseError::Refused(_))) => Err(error),
            (id, _) => Err(LeaseError::protocol(format!("an answer to {id:?}, expected {expected:?}"))),
        }
    }
}

impl<T: AsyncRead + AsyncWrite + Unpin> Channel<T> {
    pub(crate) fn request(&mut self, method: Method, params: Option<&impl Serialize>) -> Result<Id<'static>, LeaseError> {
        let id = Id::Number(self.next);
        let params = params.map(to_raw_value).transpose()?;
        let frame = encode(&Request::borrowed(method.into(), params.as_deref(), id.clone()), self.limit())?;
        self.next = self.next.wrapping_add(1);
        self.queue(frame)?;
        Ok(id)
    }

    pub(crate) fn reply(&mut self, id: &Id<'_>, value: &impl Serialize) -> Result<bool, LeaseError> {
        match success(id, value, self.limit()) {
            Ok(frame) => self.queue(frame).map(|()| true),
            Err(error) => self.refuse(id, &error).map(|()| false),
        }
    }

    pub(crate) fn refuse(&mut self, id: &Id<'_>, error: &ErrorObjectOwned) -> Result<(), LeaseError> { self.queue(refusal(id, error, self.limit())?) }

    pub(crate) async fn call<R: DeserializeOwned>(&mut self, method: Method, params: Option<&impl Serialize>) -> Result<R, LeaseError> {
        let id = self.request(method, params)?;
        self.stream.flush().await?;
        self.unflushed = false;
        self.answer(&id).await
    }

    pub(crate) async fn step(&mut self, read: bool) -> Result<Step, LeaseError> {
        poll_fn(|context| match self.unflushed && self.stream.poll_flush_unpin(context)?.is_ready() {
            true => {
                self.unflushed = false;
                Poll::Ready(Ok(Step::Flushed))
            }
            false if read => self.stream.poll_next_unpin(context).map(|line| line.transpose().map(|input| input.map_or(Step::Closed, Step::Received))),
            false => Poll::Pending,
        })
        .await
    }

    fn queue(&mut self, frame: String) -> Result<(), LeaseError> {
        self.unflushed = true;
        self.stream.start_send_unpin(frame)
    }
}

impl From<serde_path_to_error::Error<serde_json::Error>> for LeaseError {
    fn from(error: serde_path_to_error::Error<serde_json::Error>) -> Self {
        Self::Protocol { found: format!("a message that does not decode at `{}`", error.path()), source: Some(error.into_inner()) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn present<'line, D: Deserializer<'line>>(input: D) -> Result<Option<Id<'line>>, D::Error> { Id::deserialize(input).map(Some) }

fn encode(value: &impl Serialize, limit: usize) -> Result<String, LeaseError> {
    let frame = serde_json::to_string(value)?;
    (frame.len() <= limit).then_some(frame).ok_or(LeaseError::Oversized { limit })
}

pub(crate) fn success(id: &Id<'_>, value: &impl Serialize, limit: usize) -> Result<String, ErrorObjectOwned> {
    encode(&Response::new(ResponsePayload::success(value), id.clone()), limit).map_err(|error| match error {
        LeaseError::Oversized { .. } => ErrorObject::owned(OVERSIZED_RESPONSE_CODE, OVERSIZED_RESPONSE_MSG, None::<()>),
        other => internal(Report::new(other)),
    })
}

pub(crate) fn refusal(id: &Id<'_>, error: &ErrorObject<'_>, limit: usize) -> Result<String, LeaseError> {
    let refused = |request: &Id<'_>, cause: &ErrorObject<'_>| encode(&Response::new(ResponsePayload::<()>::error_borrowed(cause.borrow()), request.clone()), limit);
    let brief = ErrorCode::from(error.code()).into();
    refused(id, error).or_else(|_| refused(id, &brief)).or_else(|_| refused(&Id::Null, &brief))
}

pub(crate) fn internal(error: impl core::fmt::Display) -> ErrorObjectOwned { ErrorObject::owned(ErrorCode::InternalError.code(), error.to_string(), None::<()>) }

pub(crate) fn invalid(path: &str) -> ErrorObjectOwned { ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some(path)) }

pub(crate) fn answer<R: DeserializeOwned>(message: &RawValue) -> Result<(Id<'static>, Result<R, LeaseError>), LeaseError> {
    let Response { jsonrpc, id, payload, .. } = decode::<Response<'_, &RawValue>>(message.get().as_bytes())?;
    jsonrpc.ok_or_else(|| LeaseError::protocol("a response with no protocol version"))?;
    let reply = match payload {
        ResponsePayload::Success(raw) => decode(raw.get().as_bytes()).map_err(LeaseError::from),
        ResponsePayload::Error(error) => Err(LeaseError::Refused(Refusal { code: error.code(), message: error.message().to_owned(), data: error.data().map(|raw| raw.get().to_owned()) })),
    };
    Ok((id.into_owned(), reply))
}

pub(crate) fn incoming(frame: &Result<Box<RawValue>, LeaseError>) -> Result<Incoming<'_>, (Id<'static>, ErrorObjectOwned)> {
    let refused = |code: ErrorCode| (Id::Null, code.into());
    let message = frame.as_ref().map_err(|error| refused(if matches!(error, LeaseError::Oversized { .. }) { ErrorCode::OversizedRequest } else { ErrorCode::ParseError }))?.get();
    message.starts_with('{').ok_or_else(|| refused(ErrorCode::InvalidRequest))?;
    decode(message.as_bytes()).map_err(|_| (decode::<InvalidRequest<'_>>(message.as_bytes()).map_or(Id::Null, |request| request.id.into_owned()), ErrorCode::InvalidRequest.into()))
}

pub(crate) fn params<'input, R>(raw: Option<&'input RawValue>, read: impl FnOnce(&'input [u8]) -> Result<R, String>) -> Result<R, ErrorObjectOwned> {
    let object = raw.map(RawValue::get).filter(|text| text.starts_with('{')).ok_or_else(|| invalid("."))?;
    read(object.as_bytes()).map_err(|path| invalid(&path))
}

pub(crate) fn fields<'input, R: Deserialize<'input>>(raw: Option<&'input RawValue>) -> Result<R, ErrorObjectOwned> { params(raw, |bytes| decode(bytes).map_err(|error| error.path().to_string())) }

fn decode<'input, R: Deserialize<'input>>(message: &'input [u8]) -> Result<R, serde_path_to_error::Error<serde_json::Error>> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(message))
}
