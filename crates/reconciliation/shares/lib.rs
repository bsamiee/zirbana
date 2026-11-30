use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::path::PathBuf;
use std::string::FromUtf8Error;

use itertools::Itertools as _;
use jiff::fmt::friendly::SpanPrinter;
use nonempty_collections::NEVec;
use reqwest::StatusCode;
use sysexits::ExitCode;
use zirbana_document::{Generated, Member, Name, Refusal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Call {
    #[display("port {port}")]
    Probe { port: NonZero<u16> },
    #[display("PostgreSQL's session of `{role}` on database `{database}`")]
    Postgres { role: String, database: String },
    #[display("Valkey's `{command}` of user `{user}`")]
    Valkey { user: String, command: &'static str },
    #[display("SeaweedFS's `{action}` of `{share}`")]
    Seaweedfs { action: &'static str, share: String },
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum SharesError {
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    #[error("`PGOPTIONS` is set, whose settings every connection of a share procedure would send")]
    Options,
    #[error("{member} serves no share")]
    Unshared { member: Member },
    #[error(
        "the store keeps no loopback port for {}",
        ports.iter().format_with(", ", |(container, port), line| line(&format_args!("port {port} of `{container}`")))
    )]
    Unported { ports: NEVec<(Name, NonZero<u16>)> },
    #[error("the store's record of `{instance}` holds no {word}")]
    Unkept { instance: Name, word: Generated },
    #[error("the store's record of `{instance}` holds no {word} of `{share}`")]
    Keyless { instance: Name, share: String, word: Generated },
    #[error("database `{database}` holds version {installed} of the work schema, past version {} that this engine installs", zirbana_worker::version())]
    Version { database: String, installed: i64 },
    #[error("the work schema did not install in database `{database}`")]
    Work { database: String, source: zirbana_worker::WorkerError },
    #[error("{call} accepts no connection")]
    Connect { call: Call, source: io::Error },
    #[error("{call} failed")]
    Postgres { call: Call, source: Box<sqlx::Error> },
    #[error("{call} failed")]
    Valkey { call: Call, source: redis::RedisError },
    #[error("{call} got no whole answer")]
    Sent { call: Call, source: reqwest::Error },
    #[error("{call} answered {status}{}", fmt::from_fn(|line| if body.is_empty() { Ok(()) } else { write!(line, ": {body}") }))]
    Answered { call: Call, status: StatusCode, body: String },
    #[error("{call} gave no answer within {}", SpanPrinter::new().unsigned_duration_to_string(.within))]
    Stalled { call: Call, within: Duration },
    #[error("{call} answered JSON this engine cannot read")]
    Undecoded { call: Call, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{call} answered XML this engine cannot read")]
    Unparsed { call: Call, source: Box<quick_xml::DeError> },
    #[error("`{share}` names no bucket")]
    Bucket { share: String, source: rusty_s3::BucketError },
    #[error("`{}` holds no UTF-8 text", file.display())]
    Text { file: PathBuf, source: FromUtf8Error },
    #[error("could not walk the folder `{}`", folder.display())]
    Folder { folder: PathBuf, source: ignore::Error },
    #[error("a Traefik routers file could not be written as TOML")]
    Toml(#[from] toml::ser::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<SharesError> for NEVec<SharesError> {
    fn from(value: SharesError) -> Self { Self::new(value) }
}

impl From<&SharesError> for ExitCode {
    fn from(value: &SharesError) -> Self {
        match value {
            SharesError::Options => Self::Config,
            SharesError::Unshared { member: _ } | SharesError::Toml(_) => Self::Software,
            SharesError::Sent { call: _, source } if source.is_builder() => Self::Software,
            SharesError::Work { database: _, source } if source.transient() => Self::Unavailable,
            SharesError::Refused(_)
            | SharesError::Unported { ports: _ }
            | SharesError::Unkept { instance: _, word: _ }
            | SharesError::Keyless { instance: _, share: _, word: _ }
            | SharesError::Version { database: _, installed: _ }
            | SharesError::Work { database: _, source: _ }
            | SharesError::Bucket { share: _, source: _ }
            | SharesError::Text { file: _, source: _ }
            | SharesError::Folder { folder: _, source: _ } => Self::DataErr,
            SharesError::Connect { call: _, source: _ }
            | SharesError::Postgres { call: _, source: _ }
            | SharesError::Valkey { call: _, source: _ }
            | SharesError::Sent { call: _, source: _ }
            | SharesError::Answered { call: _, status: _, body: _ }
            | SharesError::Stalled { call: _, within: _ } => Self::Unavailable,
            SharesError::Undecoded { call: _, source: _ } | SharesError::Unparsed { call: _, source: _ } => Self::Protocol,
            SharesError::Io(source) => source.kind().into(),
        }
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod postgres;
mod procedure;
pub mod seaweedfs;
pub mod traefik;
pub mod valkey;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use procedure::{Instance, Procedure, Steps, TIMEOUT, Wanted};
