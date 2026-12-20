use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::path::PathBuf;

use crate::Label;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub struct Refusal {
    pub code: i32,
    pub message: String,
    pub data: Option<String>,
}

impl fmt::Display for Refusal {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { code, message, data } = self;
        match data {
            Some(details) => write!(output, "{code}: {message} ({details})"),
            None => write!(output, "{code}: {message}"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("session label {value:?} is empty or contains a control character")]
    InvalidLabel { value: String },
    #[error("a timed lease cannot use a lifetime of {ttl:?}")]
    InvalidLifetime { ttl: Duration },
    #[error("the session stream closed before completing the exchange")]
    Closed,
    #[error("the session peer sent an unsolicited response")]
    Unexpected,
    #[error("the session peer refused the request")]
    Refused(#[source] Refusal),
    #[error("the session peer answered for {received}, expected {expected}")]
    Identity { expected: String, received: String },
    #[error("the session peer admitted label `{received}`, expected `{expected}`")]
    Mismatch { expected: Label, received: Label },
    #[error("the session peer omitted the response protocol version")]
    Version,
    #[error("the session frame exceeded {limit} bytes")]
    Oversized { limit: NonZero<usize> },
    #[error("the session peer sent an invalid UTF-8 frame")]
    InvalidUtf8,
    #[error("the session peer sent an unterminated frame")]
    Unterminated,
    #[error("could not decode the session message at {path}")]
    Decode { path: String, source: serde_json::Error },
    #[error("could not encode the session message")]
    Encode(#[from] serde_json::Error),
    #[error("the fixture session lost its lease")]
    LeaseLost(#[source] Box<Self>),
    #[error("the session could not admit its initial hold")]
    Admission(#[source] Box<Self>),
    #[error("the session startup timed out after {timeout:?}")]
    StartupTimeout { timeout: Duration },
    #[error("the session connection timed out after {timeout:?}")]
    ConnectionTimeout { timeout: Duration },
    #[error("a session frame could not be written within {timeout:?}")]
    WriteTimeout { timeout: Duration },
    #[error("the session cleanup drain timed out after {timeout:?}")]
    DrainTimeout { timeout: Duration },
    #[error("the session endpoint belongs to process {actual:?}, expected {started}")]
    Peer { started: u32, actual: Option<u32> },
    #[error("another session process holds `{}`", path.display())]
    Locked { path: PathBuf },
    #[error("`{}` exists and is not a Unix socket", path.display())]
    NotSocket { path: PathBuf },
    #[error("could not use session endpoint `{}`", path.display())]
    Endpoint { path: PathBuf, source: io::Error },
    #[error("could not detach the session process")]
    Detach(#[source] io::Error),
    #[error("could not raise the session process's open-file limit")]
    FileLimit(#[source] io::Error),
    #[error("the session stream failed")]
    Io(#[from] io::Error),
}
