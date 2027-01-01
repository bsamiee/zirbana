use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::panic::resume_unwind;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::task::spawn_blocking;
use zirbana::errors::grouped;
use zirbana::{app::App, decoding::read, names::Name};
use zirbana_filesystem::locks::{Access, Lock, LockFile};
use zirbana_filesystem::replacement::{Content, place};
use zirbana_filesystem::{existing, replace};

use crate::access::SIGNATURE;
use crate::discovery::{Project, SourceTree, relative};
use crate::errors::{ProjectError, WriteError, inaccessible, taken};

// --- [VALUES] --------------------------------------------------------------------------

const RULES: &str = ".gitignore";
const IGNORE_ALL: &str = "*\n";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
pub struct Written {
    pub files: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    pub kept: Vec<PathBuf>,
    pub refreshed: Vec<PathBuf> = Vec::new(),
}

impl fmt::Display for Written {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lists = [("refreshed ", &self.refreshed), ("", &self.files), ("removed ", &self.removed), ("kept ", &self.kept)];
        lists.into_iter().try_for_each(|(change, paths)| paths.iter().try_for_each(|path| writeln!(out, "{change}{}", path.display())))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct TrackedFile {
    app: Name,
    digest: String,
}

struct File<'run> {
    path: &'run Path,
    recorded: Option<&'run TrackedFile>,
    desired: Option<&'run (Name, String)>,
    present: Option<Vec<u8>>,
}

impl File<'_> {
    fn is_current(&self) -> bool { self.desired.is_some_and(|(_, text)| self.present.as_deref() == Some(text.as_bytes())) }
    fn is_ours(&self) -> bool { self.recorded.is_some() || self.is_current() || self.present.as_deref().is_some_and(is_signed) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECONCILIATION]

impl SourceTree<'_> {
    pub async fn write<'app>(&self, apps: &[App], files: impl IntoIterator<Item = (&'app Name, impl AsRef<Path>, String)>) -> Result<Written, WriteError> {
        let files = files.into_iter().map(|(app, path, text)| (path.as_ref().to_owned(), (app.clone(), text))).collect_vec();
        let supplied = files.iter().map(|(_, (app, _))| app).collect::<BTreeSet<_>>();
        let unwritten = apps.iter().filter(|app| Project::of(app).is_some()).map(|app| app.id.name()).filter(|name| !supplied.contains(name)).cloned().collect();
        let root = fs_err::tokio::canonicalize(self.root).await.map_err(inaccessible(self.root))?;
        let writing = spawn_blocking(move || {
            let within = |WriteError(errors)| WriteError(errors.into_nonempty_iter().map(|error| error.within(&root)).collect());
            reconcile(&root, &unwritten, files).map_err(within)
        });
        writing.await.unwrap_or_else(|stopped| resume_unwind(stopped.into_panic()))
    }
}

fn reconcile(root: &Path, unwritten: &BTreeSet<Name>, files: Vec<(PathBuf, (Name, String))>) -> Result<Written, WriteError> {
    const RECORD: &str = ".zirbana/generated.json";
    let location = &root.join(RECORD);
    let Some((_lock, recorded)) = lock_record(location, files.is_empty()).map_err(inaccessible(location))? else { return Ok(Written::default()) };
    let files = files.into_iter().map(|(path, file)| match relative(root, &root.join(path)) {
        Ok(path) => Ok((path, file)),
        Err(error) => Err(error.of(&file.0)),
    });
    let (files, outside): (Vec<_>, Vec<_>) = files.partition_result();
    let desired = grouped::<_, _, Vec<_>>(files.iter().map(|(path, file)| (path, [file])));

    let observed = recorded.keys().chain(desired.keys().copied()).unique().map(|path| {
        let (location, desired) = (root.join(path), desired.get(path).and_then(|claims| claims.first()).copied());
        let present = existing(fs_err::canonicalize(&location)).and_then(|real| real.filter(|real| *real == location).map(fs_err::read).transpose());
        let present = present.map_err(|source| ProjectError { app: desired.map(|(app, _)| app.clone()), ..inaccessible(path)(source) })?;
        Ok(File { path, recorded: recorded.get(path), desired, present })
    });
    let (observed, unread): (Vec<_>, Vec<ProjectError>) = observed.partition_result();
    let contested = desired.iter().flat_map(|(path, claims)| {
        let former = recorded.get(*path).map(|file| &file.app).filter(|app| unwritten.contains(*app));
        let owners = iter::chain(former, claims.iter().map(|(app, _)| app));
        owners.tuple_windows().map(move |(owner, app)| taken(path, format_args!("app `{owner}`")).of(app))
    });
    let ours = observed.iter().filter(|file| file.is_ours()).map(|file| folder(file.path)).collect::<BTreeSet<_>>();
    let held = observed.iter().filter(|file| !file.is_ours()).filter_map(|file| {
        let ((app, _), folder) = (file.desired?, folder(file.path));
        let is_held = |name: &OsString| (name == RULES || !name.as_encoded_bytes().starts_with(b".")) && !ours.iter().any(|own| own.starts_with(folder.join(name)));
        let holder = match &file.present {
            Some(_) => Ok(file.path.file_name().map(ToOwned::to_owned)),
            None if ours.contains(folder) => Ok(None),
            None => foreign(&root.join(folder)).map(|names| names.into_iter().flatten().find(is_held)),
        };
        let refusal = match holder {
            Ok(name) => taken(folder, format_args!("a folder with the app's own `{}`", name?.display())),
            Err(source) => inaccessible(folder)(source),
        };
        Some(refusal.of(app))
    });
    NEVec::try_from_vec(outside.into_iter().chain(contested).chain(unread).chain(held).collect()).map_or(Ok(()), |errors| Err(WriteError(errors)))?;

    let abandoned = observed.iter().filter(|file| file.desired.is_none()).filter_map(|file| Some((file, file.recorded.filter(|recorded| !unwritten.contains(&recorded.app))?)));
    let (edited, gone): (Vec<_>, Vec<_>) = abandoned.partition(|(file, recorded)| file.present.as_deref().is_some_and(|present| digest(present) != recorded.digest));
    let removed = gone.iter().filter(|(file, _)| file.present.is_some()).map(|(file, _)| root.join(file.path)).collect_vec();
    let claimed = desired.iter().filter_map(|(path, claims)| claims.first().map(|(app, text)| ((*path).clone(), TrackedFile { app: app.clone(), digest: digest(text.as_bytes()) })));
    let retained = recorded.iter().filter(|(_, file)| unwritten.contains(&file.app)).map(|(path, file)| (path.clone(), file.clone()));
    let record = retained.chain(claimed).collect::<BTreeMap<_, _>>();

    let folders = observed.iter().map(|file| folder(file.path)).collect::<BTreeSet<_>>();
    let known = observed.iter().filter(|file| file.recorded.is_some() || file.present.is_some()).map(|file| folder(file.path)).collect::<BTreeSet<_>>();
    let opened = folders.difference(&known).filter(|folder| !folders.iter().any(|above| above != *folder && folder.starts_with(above)));
    let changed = observed.iter().filter(|file| !file.is_current()).filter_map(|file| Some((root.join(file.path), &file.desired?.1)));
    let writes = changed.map(|(path, text)| (path, Content::file(text.as_bytes(), 0o644))).chain(opened.map(|folder| (root.join(folder).join(RULES), Content::file(IGNORE_ALL, 0o644))));
    let text = serde_json::to_vec(&record).map_err(|error| inaccessible(location)(error.into()))?;
    let removals = removed.iter().map(|path| (path.clone(), Content::Absent));
    place(writes.chain(removals).chain([(location.clone(), Content::file(text, 0o644))])).map_err(inaccessible(root))?;

    let is_needed = |folder: &Path| record.keys().map(PathBuf::as_path).chain(edited.iter().map(|(file, _)| file.path)).any(|path| path.starts_with(folder));
    let is_tracked = |path: &Path| recorded.keys().any(|file| path.starts_with(folder(file)));
    let left = gone.iter().flat_map(|(file, _)| file.path.ancestors().skip(1)).filter(|folder| is_tracked(folder) && !is_needed(folder)).collect::<BTreeSet<_>>();
    let occupied = left.into_iter().rev().map(|folder| leave(&root.join(folder)).map_err(inaccessible(folder))).filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
    let occupied = occupied.into_iter().filter(|folder| removed.iter().any(|file| file.parent() == Some(folder.as_path())));
    let kept = occupied.chain(edited.iter().map(|(file, _)| root.join(file.path))).collect();
    Ok(Written { files: files.iter().map(|(path, _)| root.join(path)).collect(), removed, kept, .. })
}

// --- [FOLDERS]

fn folder(path: &Path) -> &Path { path.parent().unwrap_or_else(|| Path::new("")) }

fn foreign(folder: &Path) -> io::Result<Option<Vec<OsString>>> {
    if existing(fs_err::canonicalize(folder))?.as_deref() != Some(folder) {
        return Ok(None);
    }
    let names = fs_err::read_dir(folder)?.map_ok(|entry| entry.file_name());
    names.filter_ok(|name| name != "__pycache__" && !(name == RULES && has_own_rules(folder))).collect::<io::Result<_>>().map(Some)
}

fn has_own_rules(folder: &Path) -> bool { fs_err::read(folder.join(RULES)).is_ok_and(|text| text == IGNORE_ALL.as_bytes()) }

fn leave(folder: &Path) -> io::Result<Option<PathBuf>> {
    match foreign(folder)?.as_deref() {
        None => Ok(None),
        Some([]) => fs_err::remove_dir_all(folder).map(|()| None),
        Some(_) => has_own_rules(folder).then(|| fs_err::remove_file(folder.join(RULES))).transpose().map(|_| Some(folder.to_owned())),
    }
}

// --- [RECORD]

fn is_signed(present: &[u8]) -> bool {
    let present = str::from_utf8(present).unwrap_or_default();
    let heading = present.strip_prefix("// <auto-generated/>\n").unwrap_or(present).lines().next().unwrap_or_default();
    ["// ", "# ", r#"""""#].iter().any(|comment| heading.starts_with(comment)) && heading.contains(SIGNATURE)
}

fn digest(bytes: &[u8]) -> String { hex::encode(Sha256::digest(bytes)) }

fn lock_record(record: &Path, is_idle: bool) -> io::Result<Option<(Lock, BTreeMap<PathBuf, TrackedFile>)>> {
    if is_idle && existing(fs_err::metadata(record))?.is_none() {
        return Ok(None);
    }
    let rules = record.with_file_name(RULES);
    let is_current = existing(fs_err::read(&rules))?.is_some_and(|text| text != IGNORE_ALL.as_bytes());
    (!is_current).then(|| replace(&rules, None, format!("{IGNORE_ALL}!Cargo.lock\n").as_bytes())).transpose()?;
    let lock = LockFile::new(record.with_extension("lock")).lock(Access::Exclusive)?;
    let former = existing(fs_err::read(record))?.map(|bytes| read(&bytes).map_err(|source| io::Error::new(ErrorKind::InvalidData, source))).transpose()?;
    Ok(Some((lock, former.unwrap_or_default())))
}
