use std::io;
use std::path::PathBuf;
use std::process::ExitStatus;

use tokio::sync::oneshot::error::RecvError;
use zirbana_resources::Unset;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FixtureError {
    #[error("`{variable}` states no request that a fixture can lease")]
    Undeclared { variable: &'static str },
    #[error("the app of this fixture has no {part} `{key}`. Run `zirbana generate`, as its definition changed")]
    Absent { part: &'static str, key: &'static str },
    #[error("could not start `{}`", executable.display())]
    Start { executable: PathBuf, source: io::Error },
    #[error("{message}{}", data.as_ref().map_or_else(String::new, |subject| format!(" ({subject})")))]
    Refused { code: i32, message: String, data: Option<String> },
    #[error("the engine ended{}. It wrote the cause to standard error", status.map_or_else(String::new, |status| format!(" with {status}")))]
    Ended { status: Option<ExitStatus> },
    #[error("the engine wrote a line this crate cannot read: {line}")]
    Unreadable { line: String },
    #[error("the engine's answer was lost")]
    Unanswered(#[from] RecvError),
    #[error("could not read the JSON of a fixture")]
    Json(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Unset(#[from] Unset),
}
