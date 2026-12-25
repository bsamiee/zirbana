use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind, Write};
use std::panic::resume_unwind;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::task::spawn_blocking;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::decoding::read;
use zirbana::names::Name;
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_filesystem::{existing, replacement};

use crate::location::{ProjectError, SourceTree, unread};
use crate::variables::SIGNATURE;

// --- [VALUES] --------------------------------------------------------------------------

const MARK: &str = "*\n";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Written {
    pub files: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    pub kept: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Origin {
    app: Name,
    digest: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl SourceTree<'_> {
    pub async fn write<'app>(&self, apps: &[App], files: impl IntoIterator<Item = (&'app Name, impl AsRef<Path>, String)>) -> Result<Written, (Option<Name>, ProjectError)> {
        let files = files.into_iter().map(|(app, path, text)| (app.clone(), path.as_ref().to_owned(), text)).collect::<Vec<_>>();
        let sourced = apps.iter().filter(|app| !matches!(app.source, Source::Image(_))).map(|app| app.id.name().clone()).collect::<BTreeSet<_>>();
        let root = fs_err::tokio::canonicalize(self.root).await.map_err(|source| (None::<Name>, unread(self.root)(source)))?;
        let writing = spawn_blocking(move || write(&root, &sourced, files).map_err(|(app, error)| (app, error.within(&root))));
        writing.await.unwrap_or_else(|stopped| resume_unwind(stopped.into_panic()))
    }
}

fn write(root: &Path, sourced: &BTreeSet<Name>, files: Vec<(Name, PathBuf, String)>) -> Result<Written, (Option<Name>, ProjectError)> {
    let record = root.join(".zirbana/generated.json");
    let unrecorded = |source: io::Error| (None::<Name>, unread(&record)(source));
    if files.is_empty() && existing(fs_err::metadata(&record)).map_err(unrecorded)?.is_none() {
        return Ok(Written::default());
    }
    let (_lock, former) = open(&record).map_err(unrecorded)?;
    let save = |held: &BTreeMap<PathBuf, Origin>, next: &BTreeMap<PathBuf, Origin>| {
        let saving = (held != next).then(|| serde_json::to_string(next).map_err(io::Error::from).and_then(|text| replace(&record, &text)));
        saving.transpose().map_err(unrecorded)
    };
    let planned = files.into_iter().map(|(app, path, text)| {
        let origin = Origin { app, digest: hex::encode(Sha256::digest(&text)) };
        let edits = edits(&root.join(&path), text).map_err(|error| (Some(origin.app.clone()), error))?;
        Ok::<_, (Option<Name>, ProjectError)>((path, origin, edits))
    });
    let planned = planned.collect::<Result<Vec<_>, _>>()?;
    let recorded = iter::chain(former.clone(), planned.iter().map(|(path, origin, _)| (path.clone(), origin.clone()))).collect::<BTreeMap<_, _>>();
    save(&former, &recorded)?;
    let mut edits = planned.iter().flat_map(|(_, origin, edits)| edits.iter().map(move |edit| (origin, edit)));
    edits.try_for_each(|(origin, (path, text))| replace(path, text).map_err(|source| (Some(origin.app.clone()), unread(path)(source))))?;
    let is_needed = |path: &Path, app: &Name| planned.iter().any(|(written, ..)| written == path) || sourced.contains(app) && planned.iter().all(|(_, origin, _)| origin.app != *app);
    let (needed, obsolete): (BTreeMap<_, _>, BTreeMap<_, _>) = recorded.clone().into_iter().partition(|(path, Origin { app, .. })| is_needed(path, app));
    let retired = obsolete.into_iter().map(|(path, Origin { app, digest })| {
        let file = root.join(path);
        retire(&file, &digest).map_err(|source| (Some(app), unread(&file)(source)))
    });
    let (removed, kept): (Vec<_>, Vec<_>) = retired.collect::<Result<Vec<_>, _>>()?.into_iter().unzip();
    save(&recorded, &needed)?;
    Ok(Written { files: planned.iter().map(|(path, ..)| root.join(path)).collect(), removed: removed.into_iter().flatten().collect(), kept: kept.into_iter().flatten().collect() })
}

fn open(record: &Path) -> io::Result<(Lock, BTreeMap<PathBuf, Origin>)> {
    let mark = record.with_file_name(".gitignore");
    existing(fs_err::metadata(&mark))?.map_or_else(|| replace(&mark, MARK), |_| Ok(()))?;
    let lock = Lock::acquire(&record.with_extension("lock"), Access::Exclusive)?;
    let held = existing(fs_err::read(record))?.map(|held| read(&held).map_err(|source| io::Error::new(ErrorKind::InvalidData, source))).transpose()?;
    Ok((lock, held.unwrap_or_default()))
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

fn retire(file: &Path, digest: &str) -> io::Result<(Option<PathBuf>, Option<PathBuf>)> {
    let (folder, mark) = (file.parent().unwrap_or(file), file.with_file_name(".gitignore"));
    match (existing(fs_err::canonicalize(folder))?, existing(fs_err::read(file))?) {
        (Some(real), Some(held)) if real == folder && hex::encode(Sha256::digest(&held)) != digest => Ok((None, Some(file.to_owned()))),
        (Some(real), held) if real == folder => {
            let removed = held.map(|_| file.to_owned());
            let rule = existing(fs_err::read(&mark))?.filter(|rule| rule == MARK.as_bytes()).map(|_| mark);
            iter::chain(&removed, &rule).try_for_each(fs_err::remove_file)?;
            if let [compiled] = fs_err::read_dir(folder)?.map_ok(|entry| entry.path()).collect::<io::Result<Vec<_>>>()?.as_slice() && compiled.ends_with("__pycache__") {
                fs_err::remove_dir_all(compiled)?;
            }
            match existing(fs_err::remove_dir(folder)) {
                Err(refused) if refused.kind() == ErrorKind::DirectoryNotEmpty => Ok((removed.clone(), removed.map(|_| folder.to_owned()))),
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
