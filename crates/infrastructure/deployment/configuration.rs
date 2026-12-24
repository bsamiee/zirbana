use core::num::NonZero;
use std::path::{Path, PathBuf};

use zirbana::app::App;
use zirbana::names::Name;
use zirbana_configuration::{SourceTree, Toolchain};

use crate::DeploymentError;
use crate::host::{Host, processors};
use crate::ownership::checkout;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn source_tree<'root>(host: &'root Host, root: &'root Path, bound: NonZero<usize>) -> SourceTree<'root> {
    SourceTree::new(root).with_toolchain(Toolchain { path: Some(&host.path), compiler_root: Some(&host.root) }).with_bound(bound)
}

pub async fn write<'app>(backend: &Name, apps: impl IntoIterator<Item = &'app App>, host: &Host) -> Result<Vec<PathBuf>, DeploymentError> { write_bounded(backend, apps, host, processors()?).await }

pub(crate) async fn write_bounded<'app>(backend: &Name, apps: impl IntoIterator<Item = &'app App>, host: &Host, bound: NonZero<usize>) -> Result<Vec<PathBuf>, DeploymentError> {
    let tree = source_tree(host, &host.root, bound);
    let located = tree.locate_all(apps).await.map_err(DeploymentError::Resources)?;
    let files = tree.write(&located).await?;
    if !files.is_empty() {
        host.register(&checkout(backend, &host.root)).await?;
    }
    Ok(files)
}
