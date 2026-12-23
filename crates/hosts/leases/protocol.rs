use core::future::poll_fn;
use core::num::NonZero;
use core::pin::Pin;
use core::task::Poll;
use std::collections::VecDeque;
use std::error::Report;
use std::io::{self, ErrorKind, Write};

use bytes::{BufMut, Bytes, BytesMut};
use futures::{Sink, SinkExt, Stream, StreamExt};
use jsonrpsee_types::error::{OVERSIZED_RESPONSE_CODE, OVERSIZED_RESPONSE_MSG};
use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned, Id, InvalidRequest, Notification, Request, Response, ResponsePayload, TwoPointZero};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::error::Category;
use serde_json::value::{RawValue, to_raw_value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{Decoder, Encoder, Framed, LinesCodec, LinesCodecError};

use crate::{LeaseError, Refusal};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const FRAME_LIMIT: NonZero<usize> = NonZero::<usize>::MIN.saturating_add((1 << 20) - 1);
pub(crate) const PENDING: NonZero<usize> = NonZero::<usize>::MIN.saturating_add(15);

// --- [TYPES] ---------------------------------------------------------------------------

macro_rules! methods {
    ($($method:ident => $name:literal),+ $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub(crate) enum Method { $($method),+ }

        impl Method {
            pub(crate) fn parse(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(Self::$method),)+
                    _ => None,
                }
            }

            const fn name(self) -> &'static str {
                match self { $(Self::$method => $name),+ }
            }
        }
    };
}

methods! {
    Hold => "hold",
    Renew => "renew",
    Release => "release",
    Status => "status",
    Ping => "ping",
    Fixture => "fixture",
    Cancel => "$/cancel",
}

#[derive(Debug)]
struct Frame {
    lines: LinesCodec,
    limit: NonZero<usize>,
}

impl Decoder for Frame {
    type Item = Result<String, LeaseError>;
    type Error = LeaseError;

    fn decode(&mut self, buffer: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        let result = match self.lines.decode(buffer) {
            Ok(line) => Ok(line.map(Ok)),
            Err(LinesCodecError::MaxLineLengthExceeded) => Ok(Some(Err(LeaseError::Oversized { limit: self.limit }))),
            Err(LinesCodecError::Io(source)) if source.kind() == ErrorKind::InvalidData => Ok(Some(Err(LeaseError::protocol("a frame that is not UTF-8")))),
            Err(LinesCodecError::Io(source)) => Err(source.into()),
        };
        if buffer.is_empty() && buffer.capacity() > FRAME_LIMIT.get() / PENDING {
            *buffer = BytesMut::new();
        }
        result
    }

    fn decode_eof(&mut self, buffer: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        match self.decode(buffer)? {
            None => {
                let unterminated = !buffer.is_empty();
                *buffer = BytesMut::new();
                self.lines = LinesCodec::new_with_max_length(self.limit.get());
                Ok(unterminated.then_some(Err(LeaseError::protocol("an unterminated frame"))))
            }
            result => Ok(result),
        }
    }
}

impl Encoder<Bytes> for Frame {
    type Error = LeaseError;

    fn encode(&mut self, message: Bytes, buffer: &mut BytesMut) -> Result<(), Self::Error> {
        buffer.put(message);
        Ok(())
    }
}

pub(crate) enum Step {
    Received(Result<String, LeaseError>),
    Flushed,
    Closed,
}

#[derive(Debug)]
pub(crate) struct Channel<T> {
    stream: Framed<T, Frame>,
    pending: VecDeque<Bytes>,
    flushing: bool,
    next: u64,
}

impl<T> Channel<T> {
    pub(crate) fn new(transport: T, limit: NonZero<usize>, first: u64) -> Self {
        Self { stream: Framed::new(transport, Frame { lines: LinesCodec::new_with_max_length(limit.get()), limit }), pending: VecDeque::new(), flushing: false, next: first }
    }

    pub(crate) fn request<P: Serialize>(&mut self, method: Method, params: Option<&P>) -> Result<(Id<'static>, Bytes), LeaseError> {
        let id = Id::Number(self.next);
        let params = params.map(to_raw_value).transpose()?;
        let message = encode(&Request::borrowed(method.name(), params.as_deref(), id.clone()), self.stream.codec().limit)?;
        self.next = self.next.wrapping_add(1);
        Ok((id, message))
    }

    pub(crate) fn queue(&mut self, frame: Bytes) { self.pending.push_back(frame); }

    pub(crate) const fn pending(&self) -> usize { self.pending.len() }

    pub(crate) const fn has_output(&self) -> bool { !self.pending.is_empty() || self.flushing }
}

impl<T: AsyncRead + Unpin> Channel<T> {
    pub(crate) async fn read(&mut self) -> Result<String, LeaseError> { self.stream.next().await.ok_or(LeaseError::Closed)?? }

    pub(crate) async fn answer<R: DeserializeOwned>(&mut self, expected: &Id<'_>) -> Result<R, LeaseError> {
        let line = self.read().await?;
        match answer(&line)? {
            (id, reply) if id == *expected => reply,
            (Id::Null, Err(error @ LeaseError::Refused(_))) => Err(error),
            (id, _) => Err(LeaseError::protocol(format!("an answer to {}, expected {}", format_id(&id), format_id(expected)))),
        }
    }
}

impl<T: AsyncRead + AsyncWrite + Unpin> Channel<T> {
    pub(crate) async fn call<P: Serialize, R: DeserializeOwned>(&mut self, method: Method, params: Option<&P>) -> Result<R, LeaseError> {
        let (id, frame) = self.request(method, params)?;
        self.stream.send(frame).await?;
        self.answer(&id).await
    }

    pub(crate) async fn step(&mut self, read: bool) -> Result<Step, LeaseError> {
        poll_fn(|context| {
            let mut stream = Pin::new(&mut self.stream);
            while !self.pending.is_empty() {
                match stream.as_mut().poll_ready(context)? {
                    Poll::Ready(()) =>
                        if let Some(frame) = self.pending.pop_front() {
                            stream.as_mut().start_send(frame)?;
                            self.flushing = true;
                        },
                    Poll::Pending => break,
                }
            }
            if self.pending.is_empty() && (self.flushing || !read) && stream.as_mut().poll_flush(context)?.is_ready() {
                self.flushing = false;
                return Poll::Ready(Ok(Step::Flushed));
            }
            if !read {
                return Poll::Pending;
            }
            stream.poll_next(context).map(|line| line.transpose().map(|input| input.map_or(Step::Closed, Step::Received)))
        })
        .await
    }
}

pub(crate) struct Undecoded {
    path: String,
    source: serde_json::Error,
}

impl From<Undecoded> for LeaseError {
    fn from(Undecoded { path, source }: Undecoded) -> Self { Self::Protocol { found: format!("a message that does not decode at `{path}`"), source: Some(source) } }
}

pub(crate) enum Incoming<'line> {
    Request(Request<'line>),
    Notification(Notification<'line, Option<&'line RawValue>>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn response(id: &Id<'_>, value: &impl Serialize, limit: NonZero<usize>) -> Result<Bytes, LeaseError> { success(id, value, limit).or_else(|error| refusal(id, &error, limit)) }

pub(crate) fn success(id: &Id<'_>, value: &impl Serialize, limit: NonZero<usize>) -> Result<Bytes, ErrorObjectOwned> {
    encode(&Response::new(ResponsePayload::success(value), id.clone()), limit).map_err(|error| match error {
        LeaseError::Oversized { .. } => ErrorObject::owned(OVERSIZED_RESPONSE_CODE, OVERSIZED_RESPONSE_MSG, None::<()>),
        _ => internal(Report::new(&error)),
    })
}

pub(crate) fn refusal(id: &Id<'_>, error: &ErrorObject<'_>, limit: NonZero<usize>) -> Result<Bytes, LeaseError> {
    let frame = |request: &Id<'_>, cause: &ErrorObject<'_>| encode(&Response::new(ResponsePayload::<()>::error_borrowed(cause.borrow()), request.clone()), limit);
    match frame(id, error) {
        Err(LeaseError::Oversized { .. }) => {
            let brief = ErrorCode::from(error.code()).into();
            match frame(id, &brief) {
                Err(LeaseError::Oversized { .. }) if *id != Id::Null => frame(&Id::Null, &brief),
                result => result,
            }
        }
        result => result,
    }
}

fn encode(value: &impl Serialize, limit: NonZero<usize>) -> Result<Bytes, LeaseError> {
    struct Bounded {
        bytes: BytesMut,
        left: usize,
    }
    impl Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            (bytes.len() <= self.left).ok_or(ErrorKind::FileTooLarge)?;
            self.left -= bytes.len();
            self.bytes.put_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> { Ok(()) }
    }
    let mut output = Bounded { bytes: BytesMut::new(), left: limit.get() };
    serde_json::to_writer(&mut output, value).map_err(|error| match error.io_error_kind() {
        Some(ErrorKind::FileTooLarge) => LeaseError::Oversized { limit },
        _ => LeaseError::Encode(error),
    })?;
    output.bytes.put_u8(b'\n');
    Ok(output.bytes.freeze())
}

fn format_id(id: &Id<'_>) -> String { serde_json::to_string(id).unwrap_or_else(|_| format!("{id:?}")) }

pub(crate) fn answer<R: DeserializeOwned>(line: &str) -> Result<(Id<'static>, Result<R, LeaseError>), LeaseError> {
    let Response { jsonrpc, id, payload, .. } = decode::<Response<'_, &RawValue>>(line.as_bytes())?;
    match (jsonrpc, payload) {
        (None, _) => Err(LeaseError::protocol("a response with no protocol version")),
        (Some(TwoPointZero), payload) => Ok((
            id.into_owned(),
            match payload {
                ResponsePayload::Success(raw) => decode(raw.get().as_bytes()).map_err(LeaseError::from),
                ResponsePayload::Error(error) => Err(LeaseError::Refused(Refusal { code: error.code(), message: error.message().to_owned(), data: error.data().map(|raw| raw.get().to_owned()) })),
            },
        )),
    }
}

pub(crate) fn internal(error: impl core::fmt::Display) -> ErrorObjectOwned { ErrorObject::owned(ErrorCode::InternalError.code(), error.to_string(), None::<()>) }

pub(crate) fn invalid(path: &str) -> ErrorObjectOwned { ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some(path)) }

pub(crate) fn parse_refusal(error: &LeaseError) -> ErrorObjectOwned {
    match error {
        LeaseError::Oversized { .. } => ErrorCode::OversizedRequest,
        _ => ErrorCode::ParseError,
    }
    .into()
}

pub(crate) fn incoming(line: &str) -> Result<Incoming<'_>, (Id<'static>, ErrorObjectOwned)> {
    let input = line.as_bytes();
    let malformed = |Undecoded { source, .. }: &Undecoded| {
        if source.classify() == Category::Data && decode::<serde::de::IgnoredAny>(input).is_ok() {
            let id = decode::<InvalidRequest<'_>>(input).map_or(Id::Null, |request| request.id.into_owned());
            (id, ErrorCode::InvalidRequest.into())
        } else {
            (Id::Null, ErrorCode::ParseError.into())
        }
    };
    if !line.trim_start().starts_with('{') {
        return Err((
            Id::Null,
            match decode::<serde::de::IgnoredAny>(input) {
                Ok(_) => ErrorCode::InvalidRequest,
                Err(_) => ErrorCode::ParseError,
            }
            .into(),
        ));
    }
    decode(input).map(Incoming::Request).or_else(|error| {
        #[derive(Deserialize)]
        struct Envelope {
            #[serde(default, deserialize_with = "present")]
            id: bool,
        }

        fn present<'protocol, D: serde::Deserializer<'protocol>>(input: D) -> Result<bool, D::Error> { serde::de::IgnoredAny::deserialize(input).map(|_| true) }

        match decode::<Envelope>(input) {
            Ok(Envelope { id: false }) => decode::<Notification<'_, Option<&RawValue>>>(input).map(Incoming::Notification).map_err(|_| malformed(&error)),
            _ => Err(malformed(&error)),
        }
    })
}

pub(crate) fn fields<R: DeserializeOwned>(raw: Option<&RawValue>) -> Result<R, ErrorObjectOwned> { params(raw, |bytes| decode(bytes).map_err(|Undecoded { path, .. }| path)) }

pub(crate) fn params<'params, R>(raw: Option<&'params RawValue>, reader: impl FnOnce(&'params [u8]) -> Result<R, String>) -> Result<R, ErrorObjectOwned> {
    match raw.map(RawValue::get).filter(|text| text.trim_start().starts_with('{')) {
        Some(text) => reader(text.as_bytes()).map_err(|path| invalid(&path)),
        None => Err(invalid(".")),
    }
}

pub(crate) fn decode<'input, R: Deserialize<'input>>(bytes: &'input [u8]) -> Result<R, Undecoded> {
    let mut input = serde_json::Deserializer::from_slice(bytes);
    let value = serde_path_to_error::deserialize(&mut input).map_err(|error| Undecoded { path: error.path().to_string(), source: error.into_inner() })?;
    input.end().map_err(|source| Undecoded { path: ".".to_owned(), source })?;
    Ok(value)
}
