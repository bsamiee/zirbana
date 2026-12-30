use core::iter;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use gix::index::entry::Flags;
use gix::worktree::IndexPersistedOrInMemory;
use gix::{ObjectId, Repository, ThreadSafeRepository};
use itertools::Itertools;
use tokio::io::empty;
use tokio::process::Command;
use zirbana_filesystem::existing;
use zirbana_terminal::process::{Process, line};

use crate::source::archive::recorded_refusals;
use crate::source::refusals::{Refusal, SourceError};
use crate::source::snapshot::{Store, blocking, path_from_bytes};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Worktree {
    pub(super) index: IndexPersistedOrInMemory,
    pub(super) repository: ThreadSafeRepository,
    pub(super) folder: PathBuf,
    pub(super) prefix: PathBuf,
    pub(super) git_dir: Option<PathBuf> = None,
    pub(super) tree: Option<ObjectId> = None,
    pub(super) refusals: BTreeMap<PathBuf, Refusal> = BTreeMap::new(),
}

impl Worktree {
    pub(super) async fn discover(folder: PathBuf) -> Result<Option<Self>, SourceError> {
        let roots = folder.ancestors().map(|root| Ok::<_, SourceError>((root.to_owned(), fs_err::exists(root.join(".jj"))?, fs_err::exists(root.join(".git"))?)));
        let nearest = roots.filter_ok(|(_, is_jujutsu, is_git)| *is_jujutsu || *is_git).next().transpose()?;
        match nearest {
            Some((root, true, _)) => Self::jujutsu(root, folder).await.map(Some),
            Some((_, false, _)) | None => {
                let discovering = blocking(move || match gix::discover(&folder) {
                    Err(error) if error.is_not_found() => Ok(None),
                    discovered => Self::git(discovered?, folder),
                });
                discovering.await
            }
        }
    }

    pub(super) fn nested(&self, path: &Path) -> Result<Option<Self>, SourceError> {
        let folder = self.folder.join(path);
        let Some(_) = existing(fs_err::metadata(folder.join(".git")))? else { return Ok(None) };
        let nested = Self::git(gix::open(&folder)?, folder)?;
        let has_same_format = nested.as_ref().is_none_or(|nested| nested.index.object_hash() == self.index.object_hash());
        has_same_format.ok_or_else(|| io::Error::other("its objects have another hash than those of the repository around it"))?;
        Ok(nested)
    }

    pub(super) fn plain(store: &Store, folder: PathBuf) -> Result<Self, SourceError> {
        let mut repository = store.repository();
        repository.set_workdir(folder.clone())?;
        Ok(Self { index: repository.index_or_empty()?.into(), repository: repository.into_sync(), folder, prefix: PathBuf::new(), .. })
    }

    fn git(repository: Repository, folder: PathBuf) -> Result<Option<Self>, SourceError> {
        let root = repository.workdir().map(fs_err::canonicalize).transpose()?;
        let Some(prefix) = root.and_then(|root| folder.strip_prefix(root).map(Path::to_owned).ok()) else { return Ok(None) };
        let git_dir = fs_err::canonicalize(repository.git_dir())?;
        let refusals = recorded_refusals(&git_dir)?;
        Ok(Some(Self { index: repository.index_or_empty()?.into(), repository: without_lfs(repository)?, folder, prefix, git_dir: Some(git_dir), refusals, .. }))
    }

    async fn jujutsu(root: PathBuf, folder: PathBuf) -> Result<Self, SourceError> {
        const COMMIT_AND_CONFLICTS: &str = r#"commit_id ++ self.conflicted_files().map(|file| "\0" ++ file.path()).join("")"#;
        let revision = run_jj(&root, &["log", "--revisions", "@", "--no-graph", "--template", COMMIT_AND_CONFLICTS]).await?;
        let git_dir = run_jj(&root, &["--ignore-working-copy", "git", "root"]).await?;
        let mut fields = revision.split(|&byte| byte == 0);
        let commit = ObjectId::from_hex(fields.next().unwrap_or_default().trim_ascii())?;
        let refusals = fields.map(|path| (path_from_bytes(path).to_owned(), Refusal::Unmerged)).collect();
        let opening = blocking(move || {
            let prefix = folder.strip_prefix(&root).map_err(io::Error::other)?.to_owned();
            let mut repository = gix::open(root.join(OsStr::from_bytes(git_dir.trim_ascii_end())))?;
            repository.set_workdir(root)?;
            let tree = repository.find_commit(commit)?.tree_id()?.detach();
            let mut index = repository.index_from_tree(&tree)?;
            index.entries_mut().iter_mut().for_each(|entry| entry.flags.insert(Flags::ASSUME_VALID));
            Ok(Self { index: index.into(), repository: without_lfs(repository)?, folder, prefix, tree: Some(tree), refusals, .. })
        });
        opening.await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn without_lfs(mut repository: Repository) -> Result<ThreadSafeRepository, SourceError> {
    let mut config = repository.config_snapshot_mut();
    iter::from_fn(|| config.remove_section("filter", "lfs")).for_each(drop);
    config.commit()?;
    Ok(repository.into_sync())
}

async fn run_jj(root: &Path, arguments: &[&str]) -> Result<Vec<u8>, SourceError> {
    let mut command = Command::new("jj");
    command.arg("--repository").arg(root).args(arguments);
    let output = Process::spawn(&mut command)?.output(empty()).await?;
    Ok(output.success(|| line(iter::once(command.as_std().get_program()).chain(command.as_std().get_args())))?)
}
