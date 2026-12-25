use core::iter;
use std::io::{self, Write};
use std::panic::resume_unwind;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use tokio::task::spawn_blocking;
use zirbana::names::Name;
use zirbana_filesystem::{existing, replacement};

use crate::errors::{ProjectError, unread};
use crate::location::SourceTree;
use crate::variables::SIGNATURE;

// --- [VALUES] --------------------------------------------------------------------------

const MARK: &str = "*\n";

// --- [OPERATIONS] ----------------------------------------------------------------------

impl SourceTree<'_> {
    pub async fn write<'app>(&self, files: impl IntoIterator<Item = (&'app Name, impl AsRef<Path>, String)>) -> Result<Vec<PathBuf>, (Name, ProjectError)> {
        let files = files.into_iter().map(|(app, path, text)| (app.clone(), self.root.join(path), text)).collect::<Vec<_>>();
        let writing = spawn_blocking(move || {
            let planned = files.into_iter().map(|(app, file, text)| edits(&file, text).map_err(|error| (app.clone(), error)).map(|edits| (app, file, edits)));
            let written = planned.collect::<Result<Vec<_>, _>>()?.into_iter().map(|(app, file, edits)| {
                let replaced = edits.iter().try_for_each(|(path, text)| replace(path, text).map_err(unread(path)));
                replaced.map(|()| file).map_err(|error| (app, error))
            });
            written.collect::<Result<Vec<_>, _>>()
        });
        writing.await.unwrap_or_else(|stopped| resume_unwind(stopped.into_panic())).map_err(|(app, error)| (app, error.within(self.root)))
    }
}

fn edits(file: &Path, text: String) -> Result<Vec<(PathBuf, String)>, ProjectError> {
    let (folder, mark) = (file.parent().unwrap_or(file), file.with_file_name(".gitignore"));
    let observe = || {
        let held = existing(fs_err::read(file))?.map(|held| String::from_utf8_lossy(&held).into_owned());
        let names = existing(fs_err::read_dir(folder))?.into_iter().flatten().map_ok(|entry| entry.file_name());
        let own = names.process_results(|names| names.filter(|name| name != "__pycache__" && !name.as_encoded_bytes().starts_with(b".")).min())?;
        Ok::<_, io::Error>((held, existing(fs_err::read(&mark))?, own))
    };
    let (held, rule, own) = observe().map_err(unread(file))?;
    let is_ours = rule.as_deref() == Some(MARK.as_bytes()) || held.as_ref().is_some_and(|held| held.lines().take(3).any(|line| line.contains(SIGNATURE)));
    match rule.and(mark.file_name()).or(own.as_deref()) {
        Some(other) if !is_ours => Err(ProjectError::Taken { target: folder.to_owned(), holder: format!("a folder with the app's own `{}`", other.display()) }),
        _ => Ok(iter::chain((!is_ours).then(|| (mark, MARK.to_owned())), (held.as_ref() != Some(&text)).then(|| (file.to_owned(), text))).collect()),
    }
}

fn replace(file: &Path, text: &str) -> io::Result<()> {
    let mut staged = replacement::stage(file, 0o666)?;
    staged.write_all(text.as_bytes())?;
    staged.commit()
}
