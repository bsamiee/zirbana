use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::path::{Path, PathBuf};

use sysexits::ExitCode;
use zirbana_metrics::history::{History, Retention};
use zirbana_metrics::error::{ExportError, HistoryError};
use zirbana_plan::folder::{EngineHome, Own, Subfolder, kept};

pub mod availability;
pub mod cost;
pub mod release;
pub mod telemetry;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    History(#[from] HistoryError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("a named environment is required for deployment observation")]
    Environment,
    #[error("use a positive probe interval within the supported timestamp range")]
    Cadence,
    #[error(transparent)]
    Probe(#[from] zirbana_metrics::availability::ProbeError),
    #[error("the probe observation cannot be represented in OTLP")]
    ProbeTime,
    #[error("the endpoint did not meet its HTTP availability expectation")]
    ProbeUnavailable,
    #[error(transparent)]
    Objective(#[from] zirbana_metrics::availability::ObjectiveError),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error("store objective notifications: {0}")]
    Notifications(#[from] sqlx::Error),
    #[error("encode objective notification: {0}")]
    NotificationPayload(#[from] serde_json::Error),
    #[error("the availability webhook returned HTTP {0}")]
    Webhook(reqwest::StatusCode),
    #[error(transparent)]
    Export(#[from] ExportError),
    #[error("some release batches failed to reach observation history or the collector")]
    PartialRelease,
}

impl Error {
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::Io(error) => error.kind().into(),
            Self::History(HistoryError::Times { .. } | HistoryError::Trace(_)) => ExitCode::DataErr,
            Self::History(_) | Self::Notifications(_) | Self::NotificationPayload(_) => ExitCode::IoErr,
            Self::Http(_) | Self::Webhook(_) | Self::Export(_) | Self::PartialRelease | Self::ProbeUnavailable => ExitCode::Unavailable,
            Self::Environment | Self::Cadence | Self::Probe(_) | Self::ProbeTime | Self::Objective(_) => ExitCode::DataErr,
        }
    }
}

#[must_use]
pub fn history_file(home: &Path) -> PathBuf { kept(EngineHome::User(home), Own::In(Subfolder::Store)).join("observations.sqlite3") }

pub async fn open(path: &Path, retention: Retention) -> Result<History, Error> {
    match path.parent().filter(|directory| !directory.as_os_str().is_empty()) {
        Some(directory) => fs_err::tokio::create_dir_all(directory).await?,
        None => (),
    }
    Ok(History::open(path, retention).await?)
}

#[must_use]
pub const fn retention() -> Retention {
    Retention { age: Duration::from_secs(7 * 24 * 60 * 60), batches: NonZero::<u32>::new(20_000).unwrap(), bytes: NonZero::<u64>::new(512 * 1024 * 1024).unwrap() }
}
