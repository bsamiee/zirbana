use core::str::Utf8Error;
use std::io;
use std::path::{Path, PathBuf};

use gix::ObjectId;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use zirbana_terminal::process::CommandError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
pub enum Refusal {
    #[error("is absent from the captured source")]
    Absent,
    #[error("has content that this partial clone has not fetched")]
    Unfetched,
    #[error("holds a Git LFS pointer in place of the file")]
    LfsPointer,
    #[error("is a submodule with no checkout of its commit to read")]
    Uninitialized,
    #[error("has an unresolved merge conflict")]
    Unmerged,
    #[error("could not be read from the checkout")]
    Unreadable,
    #[error("is a folder that could not be read from the checkout")]
    UnreadableFolder,
    #[error("is not a regular file")]
    NotFile,
    #[error("is not a directory")]
    NotDirectory,
}

impl Refusal {
    pub(super) const fn is_folder(self) -> bool { matches!(self, Self::Uninitialized | Self::UnreadableFolder) }

    pub(super) fn logged(self, path: &Path) -> impl FnOnce(SourceError) -> Self {
        move |error| {
            tracing::warn!(path = %path.display(), %error, "could not read a part of the checkout");
            self
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SourceError {
    #[error("{}", paths.iter().format_with("; ", |(path, reason), write| write(&format_args!("`{}` {reason}", path.display()))))]
    Refused { paths: NEVec<(PathBuf, Refusal)> },
    #[error("`{}` is no UTF-8 path, which BuildKit requires", path.display())]
    NonUtf8 { path: PathBuf },
    #[error("`{}` is not UTF-8 text", path.display())]
    Text { path: PathBuf, source: Utf8Error },
    #[error("could not read the pattern `{pattern}` in `{}`", path.display())]
    Ignore { path: PathBuf, pattern: String, source: io::Error },
    #[error("the source holds tree {found}, where its image definition states {expected}")]
    Changed { expected: ObjectId, found: ObjectId },
    #[error(transparent)]
    Command(#[from] CommandError),
    #[error(transparent)]
    Git(#[from] gix::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl SourceError {
    pub(super) fn refused(path: impl Into<PathBuf>, reason: Refusal) -> Self { Self::Refused { paths: NEVec::new((path.into(), reason)) } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn refuse<'paths>(paths: impl IntoIterator<Item = (&'paths PathBuf, &'paths Refusal)>) -> Result<(), SourceError> {
    let paths = paths.into_iter().map(|(path, reason)| (path.clone(), *reason)).collect();
    NEVec::try_from_vec(paths).map_or(Ok(()), |paths| Err(SourceError::Refused { paths }))
}
