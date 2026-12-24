use core::fmt::Display;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, thiserror::Error)]
pub enum ProjectError {
    #[error("`{}` {reason}", project.display())]
    Refused { project: PathBuf, reason: String },
    #[error("{tool} cannot evaluate `{}`: {reason}", project.display())]
    Unavailable { tool: &'static str, project: PathBuf, reason: String },
    #[error("`{}` cannot be written, as {holder} takes its name", target.display())]
    Taken { target: PathBuf, holder: String },
    #[error("could not read project `{}`", project.display())]
    Unread { project: PathBuf, source: Arc<io::Error> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn refused(project: &Path, reason: impl Display) -> ProjectError { ProjectError::Refused { project: project.into(), reason: reason.to_string() } }

pub(crate) fn unread(project: &Path) -> impl FnOnce(io::Error) -> ProjectError { move |source| ProjectError::Unread { project: project.into(), source: Arc::new(source) } }
