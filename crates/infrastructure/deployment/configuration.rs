use std::io;
use std::path::PathBuf;

use zirbana::app::App;
use zirbana::names::Name;
use zirbana_configuration::{GeneratedFile, SourceTree, Toolchain};

use crate::DeploymentError;
use crate::host::Host;
use crate::ownership::checkout;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn source_tree(host: &Host) -> SourceTree<'_> { SourceTree::new(&host.root).with_toolchain(Toolchain { path: Some(&host.path), compiler_root: Some(&host.root) }) }

pub(crate) async fn locate<'app>(apps: impl IntoIterator<Item = &'app App>, host: &Host) -> Result<Vec<(&'app App, GeneratedFile)>, DeploymentError> {
    source_tree(host).locate_all(apps).await.map_err(DeploymentError::Resources)
}

pub(crate) async fn place(located: &[(&App, GeneratedFile)], host: &Host) -> io::Result<Vec<PathBuf>> { source_tree(host).write(located).await }

pub async fn write<'app>(backend: &Name, apps: impl IntoIterator<Item = &'app App>, host: &Host) -> Result<Vec<PathBuf>, DeploymentError> {
    let files = place(&locate(apps, host).await?, host).await?;
    if !files.is_empty() {
        host.register(&checkout(backend, &host.root)).await?;
    }
    Ok(files)
}
