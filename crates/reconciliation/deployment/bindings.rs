use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use zirbana_codegen::Artifact;
use zirbana_codegen::application::{Toolchain, Workspace};
use zirbana_document::application::App;
use zirbana_document::host::paths::{EngineHome, Location};
use zirbana_document::names::Name;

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
    let root = fs_err::tokio::canonicalize(&host.root).await?;
    let outputs = workspace(&root, host).locate_all(apps).await.map_err(DeploymentError::Resources)?;
    if outputs.is_empty() {
        return Ok(Vec::new());
    }
    let rendered = outputs.into_iter().map(|(app, placement)| (app.id.name().clone(), placement.render(app))).collect::<Vec<_>>();
    let home = host.home.clone();
    Ok(tokio::task::spawn_blocking(move || write_all(&root, &home, rendered)).await.map_err(io::Error::from)??)
}

fn write_all(root: &Path, home: &Path, rendered: Vec<(Name, Artifact)>) -> io::Result<Vec<PathBuf>> {
    let targets = rendered
        .into_iter()
        .map(|(app, Artifact { path, source })| {
            let file = root.join(path);
            let ignored = file.with_file_name(IGNORE_FILE);
            let owned = match fs_err::symlink_metadata(&ignored) {
                Ok(meta) if meta.is_file() => fs_err::read(&ignored)? == IGNORE_TEXT,
                Ok(_) => false,
                Err(error) if error.kind() == ErrorKind::NotFound => match fs_err::read_dir(ignored.parent().unwrap_or(root)) {
                    Ok(mut entries) => entries.next().transpose()?.is_none(),
                    Err(absent) if absent.kind() == ErrorKind::NotFound => true,
                    Err(unreadable) => return Err(unreadable),
                },
                Err(error) => return Err(error),
            };
            if owned {
                Ok((file, source, ignored))
            } else {
                Err(io::Error::new(ErrorKind::AlreadyExists, format!("app `{app}` needs its own directory at {}", ignored.display())))
            }
        })
        .collect::<io::Result<Vec<_>>>()?;
    let files = targets
        .into_iter()
        .map(|(file, source, ignored)| {
            write_file(&ignored, IGNORE_TEXT)?;
            write_file(&file, source.as_bytes()).map(|()| file)
        })
        .collect::<io::Result<Vec<_>>>()?;
    write_file(&EngineHome::User(home).path(Location::Root { root }), root.as_os_str().as_encoded_bytes())?;
    Ok(files)
}

fn write_file(place: &Path, wanted: &[u8]) -> io::Result<()> {
    let unchanged = match fs_err::symlink_metadata(place) {
        Ok(meta) if meta.is_file() => fs_err::read(place)? == wanted,
        Ok(meta) if meta.is_symlink() => false,
        Ok(meta) if meta.is_dir() => return Err(io::Error::new(ErrorKind::IsADirectory, format!("`{}` is a directory", place.display()))),
        Ok(_) => return Err(io::Error::new(ErrorKind::AlreadyExists, format!("`{}` is not a regular file", place.display()))),
        Err(absent) if absent.kind() == ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    if unchanged {
        return Ok(());
    }
    let mut staged = zirbana_files::stage(place, 0o666)?;
    staged.write_all(wanted)?;
    staged.commit()
}
