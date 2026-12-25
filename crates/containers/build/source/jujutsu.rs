use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use gix::ObjectId;
use gix::bstr::{BString, ByteSlice};
use gix::index::entry::Flags;
use tokio::process::Command;
use zirbana_filesystem::existing;

use crate::source::{Captured, Refusal, SourceError, bare, git};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct WorkingCopy {
    store: PathBuf,
    root: PathBuf,
    folder: PathBuf,
    commit: ObjectId,
    conflicted: Vec<(BString, Refusal)>,
}

impl WorkingCopy {
    pub(super) fn capture(self) -> Result<Captured, SourceError> {
        let mut repository = gix::open(self.store)?;
        repository.set_workdir(self.root)?;
        let tree = repository.find_commit(self.commit)?.tree_id()?.detach();
        let mut index = repository.index_from_tree(&tree)?;
        index.entries_mut().iter_mut().for_each(|entry| entry.flags.insert(Flags::ASSUME_VALID));
        let (storage, _) = bare(repository.object_hash())?;
        git::write(storage, repository, &index.into(), &self.folder, self.conflicted)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn working_copy(folder: &Path) -> Result<Option<WorkingCopy>, SourceError> {
    let Some(root) = workspace(folder)? else { return Ok(None) };
    let working = ask(root, &["log", "--revisions", "@", "--no-graph", "--template", r#"commit_id ++ self.conflicted_files().map(|file| "\0" ++ file.path()).join("")"#]).await?;
    let store = ask(root, &["--ignore-working-copy", "git", "root"]).await?;
    let (commit, conflicted) = match working.split_once_str("\0") {
        Some((commit, paths)) => (commit, paths.split(|&byte| byte == 0).map(|path| (BString::from(path), Refusal::Conflicted)).collect()),
        None => (working.as_slice(), Vec::new()),
    };
    let commit = ObjectId::from_hex(commit.trim_ascii())?;
    Ok(Some(WorkingCopy { store: root.join(OsStr::from_bytes(store.trim_ascii_end())), root: root.to_owned(), folder: folder.to_owned(), commit, conflicted }))
}

fn workspace(folder: &Path) -> Result<Option<&Path>, SourceError> {
    for root in folder.ancestors() {
        if existing(fs_err::metadata(root.join(".jj")))?.is_some_and(|found| found.is_dir()) {
            return Ok(Some(root));
        }
        if fs_err::exists(root.join(".git"))? {
            return Ok(None);
        }
    }
    Ok(None)
}

async fn ask(root: &Path, arguments: &[&str]) -> Result<Vec<u8>, SourceError> {
    let mut command = Command::new("jj");
    command.arg("--repository").arg(root).args(arguments).stdin(Stdio::null()).kill_on_drop(true);
    let line = format!("{:?}", command.as_std());
    let output = command.output().await.map_err(|source| SourceError::Start { command: line.clone(), source })?;
    if output.status.success() { Ok(output.stdout) } else { Err(SourceError::Ended { command: line, status: output.status, stderr: String::from_utf8_lossy_owned(output.stderr) }) }
}
