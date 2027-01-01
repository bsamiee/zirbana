use core::fmt::Display;
use core::sync::atomic::{AtomicU64, Ordering};
use std::borrow::Cow;

use jsonrpsee_types::{ErrorCode, ErrorObject, Id, Request, Response, ResponsePayload};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use serde_json::error::Category;
use serde_json::value::{RawValue, to_raw_value};
use serde_path_to_error::{Deserializer, Error, Track};

use crate::{LeaseError, Refusal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, derive_more::Display)]
pub struct Handle(u64);

impl Handle {
    pub(crate) fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Lease<V> {
    pub handle: Handle,
    pub values: V,
}

#[derive(Debug, Clone, Copy, strum::EnumString, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub(crate) enum Method {
    Acquire,
    Perform,
    Release,
    Status,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Performance<H, A> {
    pub(crate) handle: H,
    pub(crate) action: A,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Release {
    pub(crate) handle: Handle,
}

pub(crate) enum Command {
    Perform(Box<RawValue>),
    Release,
}

pub(crate) enum Call<R> {
    Acquire(R),
    Command(Handle, Command),
    Status,
}

impl<R: DeserializeOwned> Call<R> {
    pub(crate) fn decode(line: &str) -> (Id<'static>, Result<Self, Refusal>) {
        match read::<Request<'_>>(line) {
            Ok(Request { id, method, params, .. }) => (id.into_owned(), Self::of(&method, &params.unwrap_or(Cow::Borrowed(RawValue::NULL)))),
            Err(error) => {
                let code = match error.inner().classify() {
                    Category::Data => ErrorCode::InvalidRequest,
                    Category::Io | Category::Syntax | Category::Eof => ErrorCode::ParseError,
                };
                (Id::Null, Err(code.into()))
            }
        }
    }

    fn of(method: &str, params: &RawValue) -> Result<Self, Refusal> {
        match method.parse::<Method>().map_err(|_| ErrorCode::MethodNotFound)? {
            Method::Acquire => decode(params).map(Self::Acquire),
            Method::Perform => decode(params).map(|Performance { handle, action: IgnoredAny }| Self::Command(handle, Command::Perform(params.to_owned()))),
            Method::Release => decode(params).map(|Release { handle }| Self::Command(handle, Command::Release)),
            Method::Status => Ok(Self::Status),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENCODING]

pub(crate) fn request(id: u64, method: Method, params: &impl Serialize) -> Result<String, LeaseError> {
    let params = to_raw_value(params).map_err(LeaseError::Encode)?;
    serde_json::to_string(&Request::borrowed(method.into(), Some(&params), Id::Number(id))).map_err(LeaseError::Encode)
}

pub(crate) fn response(id: Id<'_>, outcome: Result<impl Serialize, Refusal>) -> Result<String, serde_json::Error> {
    match outcome {
        Ok(value) => serde_json::to_string(&Response::new(ResponsePayload::success(&value), id)),
        Err(refusal) => serde_json::to_string(&Response::new(ResponsePayload::<()>::error(refusal), id)),
    }
}

pub(crate) fn invalid(reason: impl Display, path: &str) -> Refusal { ErrorObject::owned(ErrorCode::InvalidParams.code(), reason.to_string(), Some(path)).into() }

// --- [DECODING]

pub(crate) fn decode<P: DeserializeOwned>(params: &RawValue) -> Result<P, Refusal> { read(params.get()).map_err(|error| invalid(error.inner(), &error.path().to_string())) }

pub(crate) fn outcome<V: DeserializeOwned>(line: &str) -> Result<(Id<'static>, Result<V, LeaseError>), LeaseError> {
    let Response { id, payload, .. } = read::<Response<'_, &RawValue>>(line)?;
    let outcome = match payload {
        ResponsePayload::Success(value) => read(value.get()).map_err(LeaseError::from),
        ResponsePayload::Error(error) => Err(LeaseError::Refused(error.into_owned().into())),
    };
    Ok((id.into_owned(), outcome))
}

pub(crate) fn read<'json, T: Deserialize<'json>>(json: &'json str) -> Result<T, Error<serde_json::Error>> {
    let (mut input, mut track) = (serde_json::Deserializer::from_str(json), Track::new());
    let value = T::deserialize(Deserializer::new(&mut input, &mut track)).and_then(|value| input.end().map(|()| value));
    value.map_err(|refused| Error::new(track.path(), refused))
}
