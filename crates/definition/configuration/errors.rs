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
    #[error("could not access `{}`", path.display())]
    Inaccessible { path: PathBuf, source: Arc<io::Error> },
}

impl ProjectError {
    pub(crate) fn within(self, root: &Path) -> Self {
        let path = |path: PathBuf| match path.strip_prefix(root) {
            Ok(rest) if rest.as_os_str().is_empty() => ".".into(),
            Ok(rest) => rest.into(),
            Err(_) => path,
        };
        let folder = format!("{}/", root.display());
        let opens = |before: &str| before.is_empty() || before.ends_with(|letter: char| letter.is_whitespace() || "\"'`([{<=:,;".contains(letter));
        let text = |text: String| {
            let text = text.replace(&format!("`{}`", root.display()), "`.`");
            text.split_inclusive(folder.as_str()).map(|piece| piece.strip_suffix(folder.as_str()).filter(|before| opens(before)).unwrap_or(piece)).collect::<String>()
        };
        match self {
            Self::Refused { project, reason } => Self::Refused { project: path(project), reason: text(reason) },
            Self::Unavailable { tool, project, reason } => Self::Unavailable { tool, project: path(project), reason: text(reason) },
            Self::Taken { target, holder } => Self::Taken { target: path(target), holder: text(holder) },
            Self::Inaccessible { path: held, source } => Self::Inaccessible { path: path(held), source },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn refused(project: &Path, reason: impl Display) -> ProjectError { ProjectError::Refused { project: project.into(), reason: reason.to_string() } }

pub(crate) fn unread(path: &Path) -> impl FnOnce(io::Error) -> ProjectError { move |source| ProjectError::Inaccessible { path: path.into(), source: Arc::new(source) } }
