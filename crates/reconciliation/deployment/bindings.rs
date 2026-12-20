use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use atomic_write_file::{AtomicWriteFile, unix};
use zirbana_codegen::Artifact;
use zirbana_codegen::application::{Toolchain, Workspace};
use zirbana_document::application::App;
use zirbana_document::host::paths::{EngineHome, Location};

use crate::DeploymentError;
use crate::host::Host;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const IGNORE_FILE: &str = ".gitignore";

pub(crate) const IGNORE_TEXT: &[u8] = b"*\n";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn workspace<'root>(root: &'root Path, host: &'root Host) -> Workspace<'root> {
    Workspace::new(root).with_toolchain(Toolchain { path: Some(&host.path), compiler_root: Some(&host.root) })
}

pub async fn generate<'app>(apps: impl IntoIterator<Item = &'app App>, host: &Host) -> Result<Vec<PathBuf>, DeploymentError> {
    fn written(place: &Path, wanted: &[u8]) -> io::Result<()> {
        let held = match fs_err::read(place) {
            Err(absent) if absent.kind() == ErrorKind::NotFound => None,
            read => Some(read?),
        };
        if held.as_deref() == Some(wanted) {
            Ok(())
        } else {
            fs_err::create_dir_all(place.with_file_name(""))?;
            let mut staged = unix::OpenOptionsExt::preserve_mode(&mut AtomicWriteFile::options(), false).mode(0o666).open(place)?;
            staged.write_all(wanted)?;
            staged.commit()
        }
    }
    let root = fs_err::tokio::canonicalize(&host.root).await?;
    let outputs = workspace(&root, host).locate_all(apps).await.map_err(DeploymentError::Resources)?;
    let files = outputs.into_iter().map(|(app, placement)| {
            let Artifact { path, source: text } = placement.render(app);
            let file = root.join(path);
            let app = app.id.name();
            let ignored = file.with_file_name(IGNORE_FILE);
            let owned = match fs_err::read(&ignored) {
                Ok(content) => content == IGNORE_TEXT,
                Err(error) if error.kind() == ErrorKind::NotFound => !fs_err::exists(&file)?,
                Err(error) => return Err(error),
            };
            owned.then(|| (file, text, ignored.clone())).ok_or_else(|| io::Error::new(ErrorKind::AlreadyExists, format!("app `{app}` needs its own directory at {}", ignored.display())))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let files = files.into_iter().map(|(file, text, ignored)| {
        written(&ignored, IGNORE_TEXT)?;
        written(&file, text.as_bytes()).map(|()| file)
    });
    let files = files.collect::<io::Result<Vec<_>>>()?;
    (!files.is_empty()).then(|| written(&EngineHome::User(&host.home).path(Location::Root { root: &root }), root.as_os_str().as_encoded_bytes())).transpose()?;
    Ok(files)
}
