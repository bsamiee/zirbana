use core::iter;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use gix::ObjectId;
use gix::bstr::BString;
use gix::index::entry::Flags;
use tokio::io::empty;
use tokio::process::Command;
use zirbana_filesystem::existing;
use zirbana_terminal::process::{Process, line};

use crate::source::git::{self, Checkout};
use crate::source::{Refusal, SourceError, blocking};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn checkout(folder: &Path) -> Result<Option<Checkout>, SourceError> {
    let mut marked = folder.ancestors().map(|root| match existing(fs_err::metadata(root.join(".jj")))? {
        Some(found) if found.is_dir() => Ok::<_, SourceError>(Some(Some(root))),
        _ => Ok(fs_err::exists(root.join(".git"))?.then_some(None)),
    });
    let Some(root) = marked.find_map(Result::transpose).transpose()?.flatten() else { return Ok(None) };
    let working = ask(root, &["log", "--revisions", "@", "--no-graph", "--template", r#"commit_id ++ self.conflicted_files().map(|file| "\0" ++ file.path()).join("")"#]).await?;
    let store = ask(root, &["--ignore-working-copy", "git", "root"]).await?;
    let mut parts = working.split(|&byte| byte == 0);
    let commit = ObjectId::from_hex(parts.next().unwrap_or_default().trim_ascii())?;
    let refused = parts.map(|path| (BString::from(path), Refusal::Unmerged)).collect();
    let (root, store) = (root.to_owned(), root.join(OsStr::from_bytes(store.trim_ascii_end())));
    let reading = blocking(move || {
        let (mut repository, storage) = git::overlaid(gix::open(store)?)?;
        repository.set_workdir(root)?;
        let tree = repository.find_commit(commit)?.tree_id()?.detach();
        let mut index = repository.index_from_tree(&tree)?;
        index.entries_mut().iter_mut().for_each(|entry| entry.flags.insert(Flags::ASSUME_VALID));
        Ok(Some(Checkout { repository, storage, index: index.into(), tree, refused }))
    });
    reading.await
}

async fn ask(root: &Path, arguments: &[&str]) -> Result<Vec<u8>, SourceError> {
    let mut command = Command::new("jj");
    command.arg("--repository").arg(root).args(arguments);
    let output = Process::spawn(&mut command)?.output(empty()).await?;
    Ok(output.success(|| line(iter::once(command.as_std().get_program()).chain(command.as_std().get_args())))?)
}
