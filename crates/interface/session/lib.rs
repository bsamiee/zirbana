#![feature(error_reporter)]

use core::str::FromStr;
use std::borrow::Cow;
use std::error::Report;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use derive_more::FromStrError;
use jsonrpsee_types::{ErrorCode, ErrorObject, ErrorObjectOwned, Id, Request, Response, ResponsePayload};
use serde::{Deserialize, Serialize};
use serde_json::error::Category;
use serde_json::value::RawValue;
use sysexits::ExitCode;
use tokio::runtime::{Builder, Runtime};
use tokio_util::codec::LinesCodecError;
use zirbana_deployment::DeploymentError;
use zirbana_document::read;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
pub enum Operation {
    #[display("start a runtime")]
    Runtime,
    #[display("start a session of its own")]
    Detach,
    #[display("read its PID namespace")]
    Namespace,
    #[display("raise its limit of open files")]
    Files,
    #[display("listen on `{}`", _0.display())]
    Listen(PathBuf),
    #[display("accept a connection")]
    Accept,
    #[display("relay between the caller and the session process")]
    Relay,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("could not {operation}")]
    Io { operation: Operation, source: io::Error },
    #[error("another session process holds `{}`", lock.display())]
    Locked { lock: PathBuf },
    #[error("could not read the process table for process {pid}, its parent, and its start")]
    Process { pid: u32, source: Option<sysinfo::Error> },
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
}

impl From<SessionError> for ExitCode {
    fn from(value: SessionError) -> Self {
        match value {
            SessionError::Io { operation: _, source } => source.into(),
            SessionError::Locked { lock: _ } => Self::TempFail,
            SessionError::Process { pid: _, source: _ } => Self::OsErr,
            SessionError::Deployment(error) => error.into(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn runtime() -> Result<Runtime, SessionError> { Builder::new_current_thread().enable_all().build().map_err(|source| SessionError::Io { operation: Operation::Runtime, source }) }

fn refusal(error: LinesCodecError) -> Result<ErrorCode, io::Error> {
    match error {
        LinesCodecError::MaxLineLengthExceeded => Ok(ErrorCode::OversizedRequest),
        LinesCodecError::Io(source) if source.kind() == ErrorKind::InvalidData => Ok(ErrorCode::ParseError),
        LinesCodecError::Io(source) => Err(source),
    }
}

fn requested<M>(line: &str) -> (Id<'_>, Result<(M, Option<Cow<'_, RawValue>>), ErrorObjectOwned>)
where M: FromStr<Err = FromStrError> {
    let request: Result<Request<'_>, ErrorObjectOwned> = read(line.as_bytes()).map_err(|refused| match refused.into_inner().classify() {
        Category::Data => ErrorCode::InvalidRequest.into(),
        Category::Io | Category::Syntax | Category::Eof => ErrorCode::ParseError.into(),
    });
    match request {
        Ok(Request { jsonrpc: _, id, method, params, extensions: _ }) => match method.parse() {
            Ok(called) => (id, Ok((called, params))),
            Err(FromStrError { .. }) => (id, Err(ErrorCode::MethodNotFound.into())),
        },
        Err(refused) => (Id::Null, Err(refused)),
    }
}

fn decoded<'params, T>(params: Option<&'params RawValue>) -> Result<T, ErrorObjectOwned>
where T: Deserialize<'params> {
    read(params.map_or("null", RawValue::get).as_bytes()).map_err(|refused| ErrorObject::owned(ErrorCode::InvalidParams.code(), ErrorCode::InvalidParams.message(), Some(refused.path().to_string())))
}

fn response<T>(outcome: Result<T, ErrorObjectOwned>, id: Id<'_>) -> String
where T: Serialize + Clone {
    Response::new(outcome.map_or_else(ResponsePayload::error, ResponsePayload::success), id).to_string()
}

fn internal(error: &(impl core::error::Error + ?Sized)) -> ErrorObjectOwned { ErrorObject::owned(ErrorCode::InternalError.code(), Report::new(error).to_string(), None::<()>) }

// --- [COMPOSITION] ---------------------------------------------------------------------

mod attach;
mod labels;
mod serve;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use attach::attach;
pub use labels::{Counts, label};
pub use serve::serve;
