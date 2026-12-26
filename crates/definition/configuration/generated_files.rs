use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind, Write};
use std::panic::resume_unwind;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::task::spawn_blocking;
use zirbana::{app::App, app::source::Source, decoding::read, names::Name};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_filesystem::{existing, replacement};

use crate::discovery::SourceTree;
use crate::errors::{ProjectError, inaccessible};
use crate::variables::SIGNATURE;

// --- [VALUES] --------------------------------------------------------------------------

const IGNORE_ALL: &str = "*\n";
const MANIFEST: &str = ".zirbana/generated.json";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Written {
    pub files: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    pub kept: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct TrackedFile {
    app: Name,
    digest: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl SourceTree<'_> {
    pub async fn write<'app>(&self, apps: &[App], files: impl IntoIterator<Item = (&'app Name, impl AsRef<Path>, String)>) -> Result<Written, (Option<Name>, ProjectError)> {
        let files = files.into_iter().map(|(app, path, text)| (app.clone(), path.as_ref().to_owned(), text)).collect::<Vec<_>>();
        let supplied = files.iter().map(|(app, ..)| app).collect::<BTreeSet<_>>();
        let unwritten_apps = apps.iter().filter(|app| !matches!(app.source, Source::Image(_))).map(|app| app.id.name()).filter(|name| !supplied.contains(name)).cloned().collect();
        let root = fs_err::tokio::canonicalize(self.root).await.map_err(|source| (None::<Name>, inaccessible(self.root)(source)))?;
        let writing = spawn_blocking(move || reconcile(&root, &unwritten_apps, files).map_err(|(app, error)| (app, error.within(&root))));
        writing.await.unwrap_or_else(|stopped| resume_unwind(stopped.into_panic()))
    }
}

fn reconcile(root: &Path, unwritten_apps: &BTreeSet<Name>, files: Vec<(Name, PathBuf, String)>) -> Result<Written, (Option<Name>, ProjectError)> {
    let manifest = root.join(MANIFEST);
    let manifest_error = |source: io::Error| (None::<Name>, inaccessible(&manifest)(source));
    if files.is_empty() && existing(fs_err::metadata(&manifest)).map_err(manifest_error)?.is_none() {
        return Ok(Written::default());
    }
    let (_lock, previous) = lock_manifest(&manifest).map_err(manifest_error)?;
    let save = |entries: &BTreeMap<PathBuf, TrackedFile>| serde_json::to_string(entries).map_err(io::Error::from).and_then(|text| replace(&manifest, &text)).map_err(manifest_error);
    let planned = files.into_iter().map(|(app, path, text)| {
        let digest = hex::encode(Sha256::digest(&text));
        match replacements(&root.join(&path), text) {
            Ok(edits) => Ok((path, TrackedFile { app, digest }, edits)),
            Err(error) => Err((Some(app), error)),
        }
    });
    let planned = planned.collect::<Result<Vec<_>, _>>()?;
    let mut recorded = iter::chain(previous.clone(), planned.iter().map(|(path, entry, _)| (path.clone(), entry.clone()))).collect::<BTreeMap<_, _>>();
    (previous != recorded).then(|| save(&recorded)).transpose()?;
    planned.iter().try_for_each(|(_, TrackedFile { app, .. }, edits)| {
        let replaced = edits.iter().try_for_each(|(path, text)| replace(path, text).map_err(inaccessible(path)));
        replaced.map_err(|error| (Some(app.clone()), error))
    })?;
    let paths = planned.iter().map(|(path, ..)| path).collect::<BTreeSet<_>>();
    let tracked_count = recorded.len();
    let obsolete = recorded.extract_if(.., |path, entry| !unwritten_apps.contains(&entry.app) && !paths.contains(path));
    let retired = obsolete.map(|(path, TrackedFile { app, digest })| {
        let file = root.join(path);
        retire(&file, &digest).map_err(|source| (Some(app), inaccessible(&file)(source)))
    });
    let (removed, kept): (Vec<_>, Vec<_>) = retired.collect::<Result<Vec<_>, _>>()?.into_iter().unzip();
    (recorded.len() != tracked_count).then(|| save(&recorded)).transpose()?;
    Ok(Written { files: planned.iter().map(|(path, ..)| root.join(path)).collect(), removed: removed.into_iter().flatten().collect(), kept: kept.into_iter().flatten().collect() })
}

fn lock_manifest(manifest: &Path) -> io::Result<(Lock, BTreeMap<PathBuf, TrackedFile>)> {
    let mark = manifest.with_file_name(".gitignore");
    existing(fs_err::metadata(&mark))?.map_or_else(|| replace(&mark, IGNORE_ALL), |_| Ok(()))?;
    let lock = Lock::acquire(&manifest.with_extension("lock"), Access::Exclusive)?;
    let held = existing(fs_err::read(manifest))?.map(|bytes| read(&bytes).map_err(|source| io::Error::new(ErrorKind::InvalidData, source))).transpose()?;
    Ok((lock, held.unwrap_or_default()))
}

fn replacements(file: &Path, text: String) -> Result<Vec<(PathBuf, String)>, ProjectError> {
    let (folder, mark) = (file.parent().unwrap_or(file), file.with_file_name(".gitignore"));
    let observe = || {
        let held = existing(fs_err::read(file))?.map(|held| String::from_utf8_lossy(&held).into_owned());
        let names = existing(fs_err::read_dir(folder))?.into_iter().flatten().map_ok(|entry| entry.file_name());
        let own = names.process_results(|names| names.filter(|name| name != "__pycache__" && !name.as_encoded_bytes().starts_with(b".")).min())?;
        Ok::<_, io::Error>((held, existing(fs_err::read(&mark))?, own))
    };
    let (held, rule, own) = observe().map_err(inaccessible(file))?;
    let is_ours = rule.as_deref() == Some(IGNORE_ALL.as_bytes()) || held.as_ref().is_some_and(|held| held.lines().take(3).any(|line| line.contains(SIGNATURE)));
    match rule.and(mark.file_name()).or(own.as_deref()) {
        Some(other) if !is_ours => Err(ProjectError::Taken { target: folder.to_owned(), holder: format!("a folder with the app's own `{}`", other.display()) }),
        _ => Ok(iter::chain((!is_ours).then(|| (mark, IGNORE_ALL.to_owned())), (held.as_ref() != Some(&text)).then(|| (file.to_owned(), text))).collect()),
    }
}

fn retire(file: &Path, digest: &str) -> io::Result<(Option<PathBuf>, Option<PathBuf>)> {
    let (folder, mark) = (file.parent().unwrap_or(file), file.with_file_name(".gitignore"));
    match (existing(fs_err::canonicalize(folder))?, existing(fs_err::read(file))?) {
        (Some(real), Some(held)) if real == folder && hex::encode(Sha256::digest(&held)) != digest => Ok((None, Some(file.to_owned()))),
        (Some(real), held) if real == folder => {
            let removed = held.map(|_| file.to_owned());
            let rule = existing(fs_err::read(&mark))?.filter(|rule| rule == IGNORE_ALL.as_bytes()).map(|_| mark);
            iter::chain(&removed, &rule).try_for_each(fs_err::remove_file)?;
            let left = fs_err::read_dir(folder)?.map_ok(|entry| entry.path()).collect::<io::Result<Vec<_>>>()?;
            match left.as_slice() {
                [compiled] if compiled.ends_with("__pycache__") => fs_err::remove_dir_all(compiled)?,
                _ => {}
            }
            match existing(fs_err::remove_dir(folder)) {
                Err(refused) if refused.kind() == ErrorKind::DirectoryNotEmpty => {
                    let kept = removed.as_ref().map(|_| folder.to_owned());
                    Ok((removed, kept))
                }
                emptied => emptied.map(|_| (removed, None)),
            }
        }
        _ => Ok((None, None)),
    }
}

fn replace(file: &Path, text: &str) -> io::Result<()> {
    let mut staged = replacement::stage(file, 0o666)?;
    staged.write_all(text.as_bytes())?;
    staged.commit()
}
