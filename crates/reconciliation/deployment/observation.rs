use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::path::{Path, PathBuf};

use sysexits::ExitCode;
use zirbana_document::host::paths::{Directory, EngineHome, Location};
use zirbana_metrics::error::{ExportFailure, HistoryFailure};
use zirbana_metrics::history::{History, Retention};

pub mod availability;
pub mod cost;
pub mod release;
pub mod telemetry;

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error(transparent)]
    History(#[from] HistoryFailure),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("a named environment is required for deployment observation")]
    Environment,
    #[error(transparent)]
    Probe(#[from] zirbana_metrics::availability::DeclarationError),
    #[error("the endpoint did not meet its HTTP availability expectation")]
    ProbeUnavailable,
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error("encode objective notification")]
    NotificationPayload(#[from] serde_json::Error),
    #[error("the availability webhook returned HTTP {0}")]
    Webhook(reqwest::StatusCode),
    #[error(transparent)]
    Export(#[from] ExportFailure),
    #[error("some release batches failed to reach observation history or the collector")]
    PartialRelease,
}

impl Failure {
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::Io(error) | Self::Export(ExportFailure::Encode(error)) => error.kind().into(),
            Self::Environment => ExitCode::Usage,
            Self::Export(ExportFailure::Setting { .. }) => ExitCode::Config,
            Self::Probe(_)
            | Self::History(
                HistoryFailure::Times { .. }
                | HistoryFailure::Trace(_)
                | HistoryFailure::Cursor(_)
                | HistoryFailure::TooLarge { .. }
                | HistoryFailure::Time(_),
            )
            | Self::Export(ExportFailure::Size { .. }) => ExitCode::DataErr,
            Self::History(HistoryFailure::ReadOnly) | Self::NotificationPayload(_) => ExitCode::Software,
            Self::History(HistoryFailure::Open { .. } | HistoryFailure::Database(_)) => ExitCode::IoErr,
            Self::Export(
                ExportFailure::ContentType { .. }
                | ExportFailure::Response(_)
                | ExportFailure::Json(_)
                | ExportFailure::Count { .. },
            ) => ExitCode::Protocol,
            Self::Http(_)
            | Self::Webhook(_)
            | Self::Export(
                ExportFailure::Transport(_)
                | ExportFailure::Status { .. }
                | ExportFailure::Connect(_)
                | ExportFailure::Grpc(_)
                | ExportFailure::Deadline(_),
            )
            | Self::PartialRelease
            | Self::ProbeUnavailable => ExitCode::Unavailable,
        }
    }
}

#[must_use]
pub fn history_file(home: &Path) -> PathBuf { EngineHome::User(home).path(Location::Directory(Directory::Store)).join("observations.sqlite3") }

pub async fn open(path: &Path, retention: Retention) -> Result<History, Failure> {
    if let Some(directory) = path.parent().filter(|directory| !directory.as_os_str().is_empty()) { fs_err::tokio::create_dir_all(directory).await?; }
    Ok(History::open(path, retention).await?)
}

pub async fn open_read_only(path: &Path) -> Result<History, Failure> { Ok(History::open_read_only(path).await?) }

#[must_use]
pub const fn retention() -> Retention {
    const { Retention { age: Duration::from_hours(168), batches: NonZero::new(20_000).unwrap(), bytes: NonZero::new(512 * 1024 * 1024).unwrap() } }
}
