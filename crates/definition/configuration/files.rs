use std::collections::BTreeSet;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use zirbana::app::App;
use zirbana::names::Name;

use crate::location::{GeneratedFile, SourceTree, canonical_target};

// --- [VALUES] --------------------------------------------------------------------------

const IGNORE_FILE: &str = ".gitignore";
const IGNORE_TEXT: &[u8] = b"*\n";

// --- [OPERATIONS] ----------------------------------------------------------------------

impl SourceTree<'_> {
    pub async fn write(&self, located: &[(&App, GeneratedFile)]) -> io::Result<Vec<PathBuf>> {
        self.write_rendered(located.iter().map(|(app, file)| (app.id.name(), file.path.as_path(), file.render(app)))).await
    }

    pub async fn write_rendered<'file>(&self, files: impl IntoIterator<Item = (&'file Name, impl AsRef<Path>, String)>) -> io::Result<Vec<PathBuf>> {
        let root = fs_err::tokio::canonicalize(self.root()).await?;
        let mut destinations = BTreeSet::new();
        let mut rendered = Vec::new();
        for (name, path, text) in files {
            let file = root.join(path);
            let canonical = canonical_target(&file).await.map_err(io::Error::other)?;
            if !canonical.starts_with(&root) || !destinations.insert(canonical) {
                return Err(io::Error::new(ErrorKind::InvalidInput, format!("app `{name}` needs its own destination inside `{}` at `{}`", root.display(), file.display())));
            }
            rendered.push((name.clone(), text, file));
        }
        tokio::task::spawn_blocking(move || write_all(rendered)).await?
    }
}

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
