use core::num::NonZero;
use std::path::PathBuf;

use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use zirbana::app::App;
use zirbana_configuration::{SourceTree, Toolchain, Written};

use crate::DeploymentError;
use crate::host::Host;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn source_tree(host: &Host, bound: NonZero<usize>) -> SourceTree<'_> {
    SourceTree { root: &host.root, toolchain: Toolchain { path: Some(&host.path), compiler_root: Some(&host.root) }, bound: Some(bound), .. }
}

pub(crate) fn discovery_secrets(app: &App) -> bool { SourceTree::reader_secrets(app).next().is_some() }

pub(crate) async fn place<'app>(host: &Host, declared: &[App], files: impl IntoIterator<Item = (&'app App, PathBuf, String)>) -> Result<Written, DeploymentError> {
    let writing = SourceTree { root: &host.root, .. }.write(declared, files.into_iter().map(|(app, path, text)| (app.id.name(), path, text))).await;
    let written = writing.map_err(|refusals| {
        let failures = refusals.into_nonempty_iter().map(|(app, error)| match app {
            Some(app) => DeploymentError::from((app, error)),
            None => error.into(),
        });
        DeploymentError::from(failures.collect::<NEVec<_>>())
    })?;
    written.removed.iter().for_each(|path| tracing::info!(path = %path.display(), "removed the generated file that no app needs"));
    written.kept.iter().for_each(|path| tracing::warn!(path = %path.display(), "no app needs the file generated here, and what your team changed or added stays"));
    Ok(written)
}
