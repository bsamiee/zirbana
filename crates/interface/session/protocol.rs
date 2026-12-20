use core::str::FromStr;
use std::borrow::Cow;
use std::io::{self, ErrorKind};

use futures::{SinkExt, StreamExt};
use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned, Id, Request, Response, ResponsePayload, TwoPointZero};
use serde::{Deserialize, Serialize};
use serde_json::error::Category;
use serde_json::value::RawValue;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{Framed, LinesCodec, LinesCodecError};
use zirbana_document::wire::read;

use crate::error::LeaseError;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn codec() -> LinesCodec { LinesCodec::new_with_max_length(1 << 20) }

#[derive(Debug)]
pub struct Messages<T>(Option<Framed<T, LinesCodec>>);

impl<T> Messages<T> {
    pub fn new(transport: T) -> Self { Self(Some(Framed::new(transport, codec()))) }
}

impl<T: AsyncRead + Unpin> Messages<T> {
    pub async fn receive(&mut self) -> io::Result<Option<Result<String, ErrorCode>>> {
        let lines = self.0.as_mut().ok_or(ErrorKind::NotConnected)?;
        match lines.next().await {
            Some(Ok(line)) => Ok(Some(Ok(line))),
            None => Ok(None),
            Some(Err(error)) => {
                let code = match error {
                    LinesCodecError::MaxLineLengthExceeded => Ok(ErrorCode::OversizedRequest),
                    LinesCodecError::Io(source) if source.kind() == ErrorKind::InvalidData => Ok(ErrorCode::ParseError),
                    LinesCodecError::Io(source) => Err(source),
                }?;
                self.0 = self.0.take().map(|lines| Framed::from_parts(lines.into_parts()));
                Ok(Some(Err(code)))
            }
        }
    }
}

impl<T: AsyncWrite + Unpin> Messages<T> {
    pub async fn send(&mut self, line: &str) -> io::Result<()> {
        self.0.as_mut().ok_or(ErrorKind::NotConnected)?.send(line).await.map_err(|error| match error {
            LinesCodecError::Io(source) => source,
            LinesCodecError::MaxLineLengthExceeded => io::Error::new(ErrorKind::InvalidData, error),
        })
    }
}

pub fn requested<M: FromStr>(line: &str) -> (Id<'_>, Result<(M, Option<Cow<'_, RawValue>>), ErrorObjectOwned>) {
    match read::<Request<'_>>(line.as_bytes()) {
        Ok(Request { id, method, params, .. }) => (id, method.parse().map(|method| (method, params)).map_err(|_| ErrorCode::MethodNotFound.into())),
        Err(refused) => (
            Id::Null,
            Err(match refused.into_inner().classify() {
                Category::Data => ErrorCode::InvalidRequest.into(),
                Category::Io | Category::Syntax | Category::Eof => ErrorCode::ParseError.into(),
            }),
        ),
    }
}

pub fn decoded<'params, T: Deserialize<'params>>(params: Option<&'params RawValue>) -> Result<T, ErrorObjectOwned> {
    read(params.map_or("null", RawValue::get).as_bytes()).map_err(|refused| ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some(refused.path().to_string())))
}

#[must_use]
pub fn response<T: Serialize + Clone>(outcome: Result<T, ErrorObjectOwned>, id: Id<'_>) -> String {
    Response::new(outcome.map_or_else(ResponsePayload::error, ResponsePayload::success), id).to_string()
}

pub fn answered<'line, T>(line: &'line str, expected: &Id<'_>) -> Result<T, LeaseError>
where T: Deserialize<'line> + Clone + 'line {
    let Response { jsonrpc, payload, id, .. } = read::<Response<'_, T>>(line.as_bytes())?;
    match (jsonrpc, payload) {
        (Some(TwoPointZero), _) if id != *expected => Err(LeaseError::Identity { expected: expected.clone().into_owned(), received: id.into_owned() }),
        (Some(TwoPointZero), ResponsePayload::Success(value)) => Ok(value.into_owned()),
        (Some(TwoPointZero), ResponsePayload::Error(error)) => Err(LeaseError::Refused(error.into_owned())),
        (None, _) => Err(LeaseError::Version),
    }
}
