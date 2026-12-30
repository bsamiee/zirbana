use std::io;
use std::path::PathBuf;
use std::process::ExitStatus;

use zirbana_resources::Unset;

use crate::protocol::{FailureClass, Part};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FixtureError {
    #[error("this fixture has no {part} of app `{app}`. Lease that app, or run `zirbana generate` if its definition changed")]
    Absent { app: &'static str, part: Part },
    #[error(transparent)]
    Unset(#[from] Unset),
    #[error("the request of `{key}` is no JSON")]
    Request { key: &'static str, source: serde_json::Error },
    #[error("could not start `{}`", executable.display())]
    Start { executable: PathBuf, source: io::Error },
    #[error("{message} ({field})")]
    Invalid { field: String, message: String },
    #[error("{message}")]
    Refused { class: FailureClass, message: String },
    #[error("the engine ended{}. It wrote the cause to standard error", status.map_or_else(String::new, |status| format!(" with {status}")))]
    Ended { status: Option<ExitStatus> },
    #[error("the engine wrote a line this crate cannot read: {line}")]
    Unreadable { line: String },
}
