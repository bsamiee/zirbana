use std::path::{Path, PathBuf};

use zirbana::app::App;
use zirbana::host::paths::{EngineHome, Location};
use zirbana_configuration::{SourceTree, Toolchain, WriteError};

use crate::DeploymentError;
use crate::host::Host;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn source_tree<'root>(root: &'root Path, host: &'root Host) -> SourceTree<'root> {
    SourceTree::new(root).with_toolchain(Toolchain { path: Some(&host.path), compiler_root: Some(&host.root) })
}

pub async fn write<'app>(apps: impl IntoIterator<Item = &'app App>, host: &Host) -> Result<Vec<PathBuf>, DeploymentError> {
    let root = fs_err::tokio::canonicalize(&host.root).await?;
    let files = source_tree(&root, host).write(apps).await.map_err(|error| match error {
        WriteError::Located(errors) => DeploymentError::Resources(errors),
        WriteError::Io(source) => source.into(),
    })?;
    if !files.is_empty() {
        let record = EngineHome::User(&host.home).path(Location::Root { root: &root });
        zirbana_filesystem::replace(&record, 0o666, root.as_os_str().as_encoded_bytes())?;
    }
    Ok(files)
}
