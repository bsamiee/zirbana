use core::future::poll_fn;
use core::num::NonZero;
use core::pin::Pin;
use core::task::Poll;
use std::collections::VecDeque;
use std::io::{self, ErrorKind, Write};

use bytes::{BufMut, Bytes, BytesMut};
use futures::{Sink, SinkExt, Stream, StreamExt};
use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned, Id, InvalidRequest, Notification, Request, Response, ResponsePayload, TwoPointZero};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::error::Category;
use serde_json::value::{RawValue, to_raw_value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{Decoder, Encoder, Framed, LinesCodec, LinesCodecError};

use crate::{Refusal, SessionError};

pub(crate) const FRAME_LIMIT: NonZero<usize> = NonZero::<usize>::MIN.saturating_add((1 << 20) - 1);
pub(crate) const PENDING: NonZero<usize> = NonZero::<usize>::MIN.saturating_add(15);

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
    type Item = Result<String, SessionError>;
    type Error = SessionError;

    fn decode(&mut self, buffer: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        let result = match self.lines.decode(buffer) {
            Ok(line) => Ok(line.map(Ok)),
            Err(LinesCodecError::MaxLineLengthExceeded) => Ok(Some(Err(SessionError::Oversized { limit: self.limit }))),
            Err(LinesCodecError::Io(source)) if source.kind() == ErrorKind::InvalidData => Ok(Some(Err(SessionError::InvalidUtf8))),
            Err(LinesCodecError::Io(source)) => Err(source.into()),
        };
        if buffer.is_empty() && buffer.capacity() > FRAME_LIMIT.get() / PENDING {
            *buffer = BytesMut::new();
        }
        result
    }

    fn decode_eof(&mut self, buffer: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        match self.decode(buffer)? {
            None if !buffer.is_empty() => {
                *buffer = BytesMut::new();
                self.lines = LinesCodec::new_with_max_length(self.limit.get());
                Ok(Some(Err(SessionError::Unterminated)))
            }
            result => Ok(result),
        }
    }
}

impl Encoder<Bytes> for Frame {
    type Error = SessionError;

    fn encode(&mut self, message: Bytes, buffer: &mut BytesMut) -> Result<(), Self::Error> {
        buffer.put(message);
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct Channel<T> {
    stream: Framed<T, Frame>,
    pending: VecDeque<Bytes>,
    next: u64,
}

impl<T> Channel<T> {
    pub(crate) fn new(transport: T, limit: NonZero<usize>, first: u64) -> Self {
        Self { stream: Framed::new(transport, Frame { lines: LinesCodec::new_with_max_length(limit.get()), limit }), pending: VecDeque::new(), next: first }
    }

    pub(crate) fn request<P: Serialize>(&mut self, method: Method, params: Option<&P>) -> Result<(Id<'static>, Bytes), SessionError> {
        let id = Id::Number(self.next);
        let params = params.map(to_raw_value).transpose()?;
        let message = encode(&Request::borrowed(method.name(), params.as_deref(), id.clone()), self.stream.codec().limit)?;
        self.next = self.next.wrapping_add(1);
        Ok((id, message))
    }

    pub(crate) fn queue(&mut self, frame: Bytes) { self.pending.push_back(frame); }

    pub(crate) const fn pending(&self) -> usize { self.pending.len() }

    pub(crate) fn has_output(&self) -> bool { !self.pending.is_empty() || !self.stream.write_buffer().is_empty() }

    pub(crate) fn into_inner(self) -> T { self.stream.into_inner() }
}

impl<T: AsyncRead + Unpin> Channel<T> {
    pub(crate) async fn read(&mut self) -> Result<String, SessionError> { self.stream.next().await.ok_or(SessionError::Closed)?? }

    pub(crate) async fn answer<R: DeserializeOwned>(&mut self, expected: &Id<'_>) -> Result<R, SessionError> {
        let line = self.read().await?;
        let (id, reply) = answer(&line)?;
        (id == *expected).ok_or_else(|| SessionError::Identity { expected: format_id(expected), received: format_id(&id) })?;
        reply
    }
}

impl<T: AsyncRead + AsyncWrite + Unpin> Channel<T> {
    pub(crate) async fn call<P: Serialize, R: DeserializeOwned>(&mut self, method: Method, params: Option<&P>) -> Result<R, SessionError> {
        let (id, frame) = self.request(method, params)?;
        self.stream.send(frame).await?;
        self.answer(&id).await
    }

    pub(crate) async fn step(&mut self, read: bool) -> Result<Option<Result<String, SessionError>>, SessionError> {
        poll_fn(|context| {
            let mut stream = Pin::new(&mut self.stream);
            while !self.pending.is_empty() {
                match stream.as_mut().poll_ready(context)? {
                    Poll::Ready(()) =>
                        if let Some(frame) = self.pending.pop_front() {
                            stream.as_mut().start_send(frame)?;
                        },
                    Poll::Pending => break,
                }
            }
            let flushed = self.pending.is_empty() && stream.as_mut().poll_flush(context)?.is_ready();
            match read {
                true => stream.poll_next(context).map(Option::transpose),
                false if flushed => Poll::Ready(Ok(None)),
                false => Poll::Pending,
            }
        })
        .await
    }
}

// --- [MESSAGES] ------------------------------------------------------------------------

pub(crate) fn response<R: Serialize>(id: &Id<'_>, result: Result<&R, &ErrorObject<'_>>, limit: NonZero<usize>) -> Result<Bytes, SessionError> {
    let payload = match result {
        Ok(value) => ResponsePayload::success(value),
        Err(error) => ResponsePayload::error_borrowed(error.borrow()),
    };
    encode(&Response::new(payload, id.clone()), limit)
}

fn encode(value: &impl Serialize, limit: NonZero<usize>) -> Result<Bytes, SessionError> {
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
        Some(ErrorKind::FileTooLarge) => SessionError::Oversized { limit },
        _ => SessionError::Encode(error),
    })?;
    output.bytes.put_u8(b'\n');
    Ok(output.bytes.freeze())
}

fn format_id(id: &Id<'_>) -> String { serde_json::to_string(id).unwrap_or_else(|_| format!("{id:?}")) }

pub(crate) fn answer<R: DeserializeOwned>(line: &str) -> Result<(Id<'static>, Result<R, SessionError>), SessionError> {
    let Response { jsonrpc, id, payload, .. } = decode::<Response<'_, &RawValue>>(line.as_bytes())?;
    match (jsonrpc, payload) {
        (None, _) => Err(SessionError::Version),
        (Some(TwoPointZero), payload) => Ok((
            id.into_owned(),
            match payload {
                ResponsePayload::Success(raw) => decode(raw.get().as_bytes()),
                ResponsePayload::Error(error) => Err(SessionError::Refused(Refusal { code: error.code(), message: error.message().to_owned(), data: error.data().map(|raw| raw.get().to_owned()) })),
            },
        )),
    }
}

pub(crate) fn internal(error: impl core::fmt::Display) -> ErrorObjectOwned { ErrorObject::owned(ErrorCode::InternalError.code(), error.to_string(), None::<()>) }

pub(crate) fn invalid(path: &str) -> ErrorObjectOwned { ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some(path)) }

pub(crate) fn parse_refusal(error: &SessionError) -> ErrorObjectOwned {
    match error {
        SessionError::Oversized { .. } => ErrorCode::OversizedRequest,
        _ => ErrorCode::ParseError,
    }
    .into()
}

pub(crate) enum Incoming<'line> {
    Request(Request<'line>),
    Notification(Notification<'line, Option<&'line RawValue>>),
}

pub(crate) fn incoming(line: &str) -> Result<Incoming<'_>, (Id<'static>, ErrorObjectOwned)> {
    let input = line.as_bytes();
    let invalid = || (Id::Null, ErrorCode::InvalidRequest.into());
    let malformed = |error: &SessionError| match error {
        SessionError::Decode { source, .. } if source.classify() == Category::Data => {
            let id = decode::<InvalidRequest<'_>>(input).map_or(Id::Null, |request| request.id.into_owned());
            (id, ErrorCode::InvalidRequest.into())
        }
        _ => (Id::Null, ErrorCode::ParseError.into()),
    };
    if !line.trim_start().starts_with('{') {
        return Err(decode::<serde::de::IgnoredAny>(input).map_or_else(|error| malformed(&error), |_| invalid()));
    }
    decode(input).map(Incoming::Request).or_else(|error| {
        #[derive(Deserialize)]
        struct Envelope {
            #[serde(default, deserialize_with = "present")]
            id: bool,
        }

        fn present<'wire, D: serde::Deserializer<'wire>>(input: D) -> Result<bool, D::Error> { serde::de::IgnoredAny::deserialize(input).map(|_| true) }

        match decode::<Envelope>(input) {
            Ok(Envelope { id: false }) => decode::<Notification<'_, Option<&RawValue>>>(input).map(Incoming::Notification).map_err(|_| malformed(&error)),
            _ => Err(malformed(&error)),
        }
    })
}

pub(crate) fn params<'params, R>(raw: Option<&'params RawValue>, reader: impl FnOnce(&'params [u8]) -> Result<R, String>) -> Result<R, ErrorObjectOwned> {
    match raw.map(RawValue::get).filter(|text| text.trim_start().starts_with('{')) {
        Some(text) => reader(text.as_bytes()).map_err(|path| invalid(&path)),
        None => Err(invalid(".")),
    }
}

pub(crate) fn decode<'input, R: Deserialize<'input>>(bytes: &'input [u8]) -> Result<R, SessionError> {
    let mut input = serde_json::Deserializer::from_slice(bytes);
    let value = serde_path_to_error::deserialize(&mut input).map_err(|error| SessionError::Decode { path: error.path().to_string(), source: error.into_inner() })?;
    input.end().map_err(|source| SessionError::Decode { path: ".".to_owned(), source })?;
    Ok(value)
}

pub(crate) fn field_path(error: SessionError) -> String {
    match error {
        SessionError::Decode { path, .. } => path,
        _ => ".".to_owned(),
    }
}
