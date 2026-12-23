use std::ffi::OsStr;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use gix::bstr::{BString, ByteSlice};
use gix::{ObjectId, Repository};
use tokio::process::Command;

use crate::source::{Captured, Refusal, SourceError, submodules};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct WorkingCopy {
    pub(super) store: PathBuf,
    commit: ObjectId,
    conflicted: Vec<(BString, Refusal)>,
    prefix: PathBuf,
}

impl WorkingCopy {
    pub(super) fn capture(self, repository: &Repository) -> Result<Captured, SourceError> {
        let tree = repository.find_commit(self.commit)?.tree_id()?.detach();
        Ok(Captured { tree, prefix: self.prefix, refused: self.conflicted, submodules: submodules::checkouts(repository)? })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn working_copy(folder: &Path) -> Result<Option<WorkingCopy>, SourceError> {
    let Some(root) = workspace(folder)? else { return Ok(None) };
    let working = ask(root, &["log", "--revisions", "@", "--no-graph", "--template", r#"commit_id ++ conflicted_files().map(|file| "\0" ++ file.path()).join("")"#]).await?;
    let store = ask(root, &["--ignore-working-copy", "git", "root"]).await?;
    let (commit, conflicted) = match working.split_once_str("\0") {
        Some((commit, paths)) => (commit, paths.split(|&byte| byte == 0).map(|path| (BString::from(path), Refusal::Conflicted)).collect()),
        None => (working.as_slice(), Vec::new()),
    };
    let commit = ObjectId::from_hex(commit.trim_ascii())?;
    let prefix = folder.strip_prefix(root).unwrap_or_else(|_| Path::new("")).to_owned();
    Ok(Some(WorkingCopy { store: root.join(OsStr::from_bytes(store.trim_ascii_end())), commit, conflicted, prefix }))
}

fn workspace(folder: &Path) -> Result<Option<&Path>, SourceError> {
    for root in folder.ancestors() {
        match fs_err::metadata(root.join(".jj")) {
            Ok(found) if found.is_dir() => return Ok(Some(root)),
            Ok(_) => (),
            Err(absent) if absent.kind() == ErrorKind::NotFound => (),
            Err(source) => return Err(source.into()),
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
