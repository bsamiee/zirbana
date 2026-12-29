use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind, Write};
use std::panic::resume_unwind;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::task::spawn_blocking;
use zirbana::{app::App, decoding::read, names::Name};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_filesystem::{existing, replacement};

use crate::discovery::{GeneratedFile, SourceTree};
use crate::errors::{ProjectError, inaccessible};
use crate::variables::SIGNATURE;

// --- [VALUES] --------------------------------------------------------------------------

const IGNORE_ALL: &str = "*\n";
const MANIFEST: &str = ".zirbana/generated.json";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct Written {
    pub files: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    pub kept: Vec<PathBuf>,
}

impl core::fmt::Display for Written {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.files.iter().try_for_each(|path| writeln!(out, "{}", path.display()))?;
        self.removed.iter().try_for_each(|path| writeln!(out, "removed {}", path.display()))?;
        self.kept.iter().try_for_each(|path| writeln!(out, "kept {}", path.display()))
    }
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
        let unwritten_apps = apps.iter().filter(|app| Self::reader(app).is_some()).map(|app| app.id.name()).filter(|name| !supplied.contains(name)).cloned().collect();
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
    let mut owners = BTreeMap::new();
    let previous_folders = previous.keys().filter_map(|path| path.parent()).collect::<BTreeSet<_>>();
    let planned = files.into_iter().map(|(app, path, text)| {
        let path = GeneratedFile::relative(root, &root.join(path)).map_err(|error| (Some(app.clone()), error))?;
        let previous_owner = previous.get(&path).map(|entry| &entry.app).filter(|owner| unwritten_apps.contains(*owner));
        let duplicate = owners.insert(path.clone(), app.clone());
        let owner = previous_owner.or(duplicate.as_ref());
        let digest = hex::encode(Sha256::digest(&text));
        let replace = || replacements(&root.join(&path), text, previous.contains_key(&path), path.parent().is_some_and(|folder| previous_folders.contains(folder)));
        match owner.map_or_else(replace, |owner| Err(ProjectError::Taken { target: path.clone(), holder: format!("app `{owner}`") })) {
            Ok(edits) => Ok((path, TrackedFile { app, digest }, edits)),
            Err(error) => Err((Some(app), error)),
        }
    });
    let planned = planned.collect::<Result<Vec<_>, _>>()?;
    let mut recorded = previous.clone();
    let written = planned.iter().try_for_each(|(path, entry, edits)| {
        let replaced = edits.iter().try_for_each(|(file, text)| replace(file, text).map_err(inaccessible(file)));
        replaced
            .map(|()| {
                recorded.insert(path.clone(), entry.clone());
            })
            .map_err(|error| (Some(entry.app.clone()), error))
    });
    written.and((previous != recorded).then(|| save(&recorded)).transpose())?;
    let tracked_count = recorded.len();
    let active = |path: &PathBuf, entry: &TrackedFile| unwritten_apps.contains(&entry.app) || owners.contains_key(path);
    let folders = recorded.iter().filter(|(path, entry)| active(path, entry)).filter_map(|(path, _)| path.parent().map(Path::to_owned)).collect::<BTreeSet<_>>();
    let obsolete = recorded.extract_if(.., |path, entry| !active(path, entry));
    let retired = obsolete.map(|(path, TrackedFile { app, digest })| {
        let shared = path.parent().is_some_and(|folder| folders.contains(folder));
        let file = root.join(path);
        retire(&file, &digest, shared).map_err(|source| (Some(app), inaccessible(&file)(source)))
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

fn replacements(file: &Path, text: String, tracked: bool, known_folder: bool) -> Result<Vec<(PathBuf, String)>, ProjectError> {
    let (folder, mark) = (file.parent().unwrap_or(file), file.with_file_name(".gitignore"));
    let observe = || {
        let held = existing(fs_err::read(file))?.map(|held| String::from_utf8_lossy(&held).into_owned());
        let names = existing(fs_err::read_dir(folder))?.into_iter().flatten().map_ok(|entry| entry.file_name());
        let own = names.process_results(|names| names.filter(|name| name != "__pycache__" && !name.as_encoded_bytes().starts_with(b".")).min())?;
        Ok::<_, io::Error>((held, existing(fs_err::read(&mark))?, own))
    };
    let (held, rule, own) = observe().map_err(inaccessible(file))?;
    let generated = held.as_deref().is_some_and(|source| {
        let heading = source.strip_prefix("// <auto-generated/>\n").unwrap_or(source);
        (heading.starts_with("// Resources of app `") || heading.starts_with("\"\"\"Resources of app `")) && heading.lines().next().is_some_and(|line| line.contains(SIGNATURE))
    });
    let is_ours = tracked || known_folder && held.is_none() || generated || rule.as_deref() == Some(IGNORE_ALL.as_bytes()) && held.as_ref().map_or(own.is_none(), |held| held == &text);
    match rule.and(mark.file_name()).or(own.as_deref()) {
        Some(other) if !is_ours => Err(ProjectError::Taken { target: folder.to_owned(), holder: format!("a folder with the app's own `{}`", other.display()) }),
        _ => Ok(iter::chain((!is_ours).then(|| (mark, IGNORE_ALL.to_owned())), (held.as_ref() != Some(&text)).then(|| (file.to_owned(), text))).collect()),
    }
}

fn retire(file: &Path, digest: &str, shared: bool) -> io::Result<(Option<PathBuf>, Option<PathBuf>)> {
    let (folder, mark) = (file.parent().unwrap_or(file), file.with_file_name(".gitignore"));
    match (existing(fs_err::canonicalize(folder))?, existing(fs_err::read(file))?) {
        (Some(real), Some(held)) if real == folder && hex::encode(Sha256::digest(&held)) != digest => Ok((None, Some(file.to_owned()))),
        (Some(real), held) if real == folder && shared => held.map(|_| fs_err::remove_file(file).map(|()| file.to_owned())).transpose().map(|removed| (removed, None)),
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
