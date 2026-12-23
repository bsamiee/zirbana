use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use zirbana::app::App;
use zirbana::names::Name;

use crate::errors::ProjectError;
use crate::location::SourceTree;

// --- [VALUES] --------------------------------------------------------------------------

const IGNORE_FILE: &str = ".gitignore";
const IGNORE_TEXT: &[u8] = b"*\n";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error("{}", _0.iter().map(|(app, error)| format!("{app}: {error}")).collect::<Vec<_>>().join("\n"))]
    Located(NEVec<(Name, ProjectError)>),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl SourceTree<'_> {
    pub async fn write<'app>(&self, apps: impl IntoIterator<Item = &'app App>) -> Result<Vec<PathBuf>, WriteError> {
        let root = fs_err::tokio::canonicalize(self.root()).await?;
        let files = self.locate_all(apps).await.map_err(WriteError::Located)?;
        let rendered = files.into_iter().map(|(app, file)| (app.id.name().clone(), file.render(app), root.join(file.path))).collect::<Vec<_>>();
        Ok(tokio::task::spawn_blocking(move || write_all(rendered)).await.map_err(io::Error::from)??)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn write_all(rendered: Vec<(Name, String, PathBuf)>) -> io::Result<Vec<PathBuf>> {
    let targets = rendered
        .into_iter()
        .map(|(app, source, file)| {
            let ignored = file.with_file_name(IGNORE_FILE);
            let owned = match fs_err::symlink_metadata(&ignored) {
                Ok(held) if held.is_file() => fs_err::read(&ignored)? == IGNORE_TEXT,
                Ok(_) => false,
                Err(absent) if absent.kind() == ErrorKind::NotFound => match fs_err::read_dir(file.with_file_name("")) {
                    Ok(mut entries) => entries.next().transpose()?.is_none(),
                    Err(missing) if missing.kind() == ErrorKind::NotFound => true,
                    Err(unreadable) => return Err(unreadable),
                },
                Err(error) => return Err(error),
            };
            owned.then_some((file, source, ignored.clone())).ok_or_else(|| io::Error::new(ErrorKind::AlreadyExists, format!("app `{app}` needs its own directory at {}", ignored.display())))
        })
        .collect::<io::Result<Vec<_>>>()?;
    targets
        .into_iter()
        .map(|(file, source, ignored)| {
            write_file(&ignored, IGNORE_TEXT)?;
            write_file(&file, source.as_bytes()).map(|()| file)
        })
        .collect()
}

fn write_file(file: &Path, bytes: &[u8]) -> io::Result<()> {
    let is_current = match fs_err::symlink_metadata(file) {
        Ok(held) if held.is_file() => fs_err::read(file)? == bytes,
        Ok(held) if held.is_symlink() => false,
        Ok(held) if held.is_dir() => return Err(io::Error::new(ErrorKind::IsADirectory, format!("`{}` is a directory", file.display()))),
        Ok(_) => return Err(io::Error::new(ErrorKind::AlreadyExists, format!("`{}` is not a regular file", file.display()))),
        Err(absent) if absent.kind() == ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    if is_current {
        return Ok(());
    }
    let mut staged = zirbana_filesystem::replacement::stage(file, 0o666)?;
    staged.write_all(bytes)?;
    staged.commit()
}
