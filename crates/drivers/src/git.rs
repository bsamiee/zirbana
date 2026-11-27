use core::net::Ipv4Addr;
use std::collections::BTreeMap;
use std::error::Report;
use std::ffi::{OsStr, OsString};
use std::io;
use std::net::TcpStream;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use gix::ObjectId;
use gix::bstr::{BStr, BString, ByteSlice as _};
use gix::date::parse::TimeBuf;
use gix::diff::index::Action;
use gix::index::entry::Stage;
use gix::object::tree::EntryKind;
use gix::progress::Discard;
use gix::refs::transaction::PreviousValue;
use gix::status::index_worktree::Item;
use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
use gix::status::tree_index::TrackRenames;
use gix::status::{Submodule, UntrackedFiles};
use gix::submodule::config::Ignore;
use gix::url::Scheme;
use gix::worktree::stack::state::attributes::Source;
use hmac_sha256::Hash;
use tokio::net::TcpSocket;
use tokio::process::Command;
use tokio::task::{self, JoinHandle, JoinSet};

pub const SNAPSHOTS: &str = "refs/zirbana/snapshots/";

#[derive(Debug)]
pub struct Snapshot {
    pub tree: ObjectId,
    pub commit: ObjectId,
    pub revision: Option<ObjectId>,
    pub epoch: i64,
    pub entered: BTreeMap<BString, Entered>,
    pub submodules: bool,
    pub repository: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entered {
    Blob { size: u64 },
    Commit { id: ObjectId },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Unbuilt {
    #[display("is under large-file storage, which a builder checks out as its pointer file")]
    Stored,
    #[display("is a submodule holding uncommitted work, which its commit leaves out")]
    Unclean,
    #[display("is a submodule of a remote no builder reaches, which fetches over `http`, `https`, or `git` with no credential")]
    Unreached,
    #[display("is unmerged outside the paths, and Git writes no tree of an index holding it")]
    Unmerged,
}

#[derive(Debug, thiserror::Error)]
pub enum Unsnapped {
    #[error("`{path}` {reason}")]
    Refused { path: BString, reason: Unbuilt },
    #[error(transparent)]
    Git(#[from] gix::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

pub async fn snapshot(folder: PathBuf, pathspecs: Vec<String>) -> Result<Snapshot, Unsnapped> { task::spawn_blocking(move || written(&folder, &pathspecs)).await.map_err(io::Error::from)? }

fn written(folder: &Path, pathspecs: &[String]) -> Result<Snapshot, Unsnapped> {
    let mut repo = gix::open(folder)?;
    let index = repo.index_or_empty()?;
    let revision = repo.head()?.try_peel_to_id()?.map(gix::Id::detach);
    let head = repo.head_tree_id_or_empty()?.detach();
    let patterns = pathspecs.iter().map(|pathspec| BString::from(pathspec.as_str())).collect::<Vec<_>>();
    let mut pathspec = repo.pathspec(true, &patterns, true, &index, Source::WorktreeThenIdMapping)?;
    let refused = |path: &BStr, reason| Unsnapped::Refused { path: path.to_owned(), reason };
    let mut attributes = repo.attributes_only(&index, Source::WorktreeThenIdMapping)?;
    let mut filter = attributes.selected_attribute_matches(["filter"]);
    let mut stored = |path: &BStr| {
        let lfs = |matched: gix::attrs::search::Match<'_>| matched.assignment.state == gix::attrs::StateRef::Value("lfs".into());
        Ok::<_, gix::Error>(attributes.at_entry(path, None)?.matching_attributes(&mut filter) && filter.iter_selected().any(lfs))
    };
    for entry in index.entries() {
        let path = entry.path(&index);
        match (pathspec.is_included(path, Some(entry.mode.is_submodule())), entry.stage()) {
            (true, _) if stored(path)? => return Err(refused(path, Unbuilt::Stored)),
            (true, _) | (false, Stage::Unconflicted) => {}
            (false, Stage::Base | Stage::Ours | Stage::Theirs) => return Err(refused(path, Unbuilt::Unmerged)),
        }
    }
    let mut editor = repo.edit_tree(head)?;
    let mut entered = BTreeMap::new();
    repo.tree_index_status(&head, &index, None, TrackRenames::Disabled, |change, _, _| {
        let Some((location, _, mode, id)) = change.rhs_fields() else {
            editor.remove(change.location())?;
            return Ok(Action::Continue(()));
        };
        let kind = mode.to_tree_entry_mode().map_or(EntryKind::Blob, EntryKind::from);
        editor.upsert(location, kind, id)?;
        let taken = match kind {
            EntryKind::Commit => Entered::Commit { id: id.to_owned() },
            EntryKind::Blob | EntryKind::BlobExecutable | EntryKind::Link | EntryKind::Tree => Entered::Blob { size: repo.find_header(id)?.size() },
        };
        entered.insert(location.to_owned(), taken);
        Ok(Action::Continue(()))
    })?;
    let capabilities = repo.filesystem_options()?;
    let kept = |kind, entry: Option<gix::index::entry::Mode>| {
        let tracked = entry.and_then(|mode| mode.to_tree_entry_mode()).map(EntryKind::from);
        match (kind, tracked) {
            (EntryKind::Blob, Some(EntryKind::Link)) if !capabilities.symlink => EntryKind::Link,
            (EntryKind::Blob | EntryKind::BlobExecutable, tracked) if !capabilities.executable_bit => tracked.filter(|&mode| mode == EntryKind::BlobExecutable).unwrap_or(EntryKind::Blob),
            (kind, _) => kind,
        }
    };
    let (mut pipeline, _) = repo.filter_pipeline(None)?;
    for item in repo
        .status(Discard)?
        .untracked_files(UntrackedFiles::Files)
        .index_worktree_submodules(Submodule::Given { ignore: Ignore::None, check_dirty: false })
        .index_worktree_rewrites(None)
        .into_index_worktree_iter(patterns)?
    {
        let (path, entry) = match item? {
            Item::Modification { entry: _, entry_index: _, rela_path, status: EntryStatus::Change(Change::SubmoduleModification(status)) } => {
                let id = status.checked_out_head_id.filter(|_| status.changes.as_ref().is_none_or(Vec::is_empty)).ok_or_else(|| refused(rela_path.as_ref(), Unbuilt::Unclean))?;
                let ignored = repo.submodules()?.into_iter().flatten().find(|module| module.path().is_ok_and(|path| path == rela_path)).map(|module| module.ignore()).transpose()?;
                if ignored.flatten() != Some(Ignore::All) {
                    editor.upsert(&rela_path, EntryKind::Commit, id)?;
                    entered.insert(rela_path, Entered::Commit { id });
                }
                continue;
            }
            Item::Modification {
                entry,
                entry_index: _,
                rela_path,
                status: EntryStatus::Change(Change::Removed | Change::Modification { .. } | Change::Type { .. }) | EntryStatus::IntentToAdd | EntryStatus::Conflict { .. },
            } => (rela_path, Some(entry.mode)),
            Item::DirectoryContents { entry, collapsed_directory_status: _ } if entry.status == gix::dir::entry::Status::Untracked => {
                (!stored(entry.rela_path.as_bstr())?).ok_or_else(|| refused(entry.rela_path.as_bstr(), Unbuilt::Stored))?;
                (entry.rela_path, None)
            }
            Item::Modification { entry: _, entry_index: _, rela_path: _, status: EntryStatus::NeedsUpdate(_) }
            | Item::DirectoryContents { entry: _, collapsed_directory_status: _ }
            | Item::Rewrite { .. } => continue,
        };
        let Some((id, kind, metadata)) = pipeline.worktree_file_to_object(path.as_ref(), &index)? else {
            editor.remove(&path)?;
            entered.remove(&path);
            continue;
        };
        editor.upsert(&path, kept(kind, entry), id)?;
        let taken = match kind {
            EntryKind::Commit => Entered::Commit { id },
            EntryKind::Blob | EntryKind::BlobExecutable | EntryKind::Link | EntryKind::Tree => Entered::Blob { size: metadata.len() },
        };
        entered.insert(path, taken);
    }
    let tree = editor.write()?.detach();
    let mut submodules = false;
    if let written = repo.find_tree(tree)?
        && let Some(modules) = written.find_entry(".gitmodules").map(|entry| entry.object()).transpose()?
    {
        let modules = gix::submodule::File::from_bytes(&modules.data, None::<PathBuf>, &gix::config::File::default())?;
        for name in modules.names() {
            let path = modules.path(name)?;
            let linked = written.lookup_entry(path.split(|&byte| byte == b'/'))?.is_some_and(|entry| entry.mode().is_commit()) && pathspec.is_included(path.as_bstr(), Some(true));
            if linked && !matches!(modules.url(name)?.scheme, Scheme::Http | Scheme::Https | Scheme::Git) {
                return Err(refused(path.as_bstr(), Unbuilt::Unreached));
            }
            submodules |= linked;
        }
    }
    let name = format!("{SNAPSHOTS}{tree}");
    let named = repo.try_find_reference(name.as_str())?.map(|mut reference| reference.peel_to_commit()).transpose()?;
    let standing = named.filter(|commit| commit.parent_ids().map(gix::Id::detach).eq(revision)).map(|commit| commit.id);
    let commit = match (revision, standing) {
        (Some(revision), _) if tree == head => revision,
        (_, Some(commit)) => commit,
        (_, None) => {
            let committer = repo.committer_or_set_generic_fallback()?.to_owned()?;
            let author = repo.author().transpose()?.map(|author| author.to_owned()).transpose()?.unwrap_or_else(|| committer.clone());
            let (mut one, mut other) = (TimeBuf::default(), TimeBuf::default());
            repo.new_commit_as(committer.to_ref(&mut one), author.to_ref(&mut other), "zirbana snapshot", tree, revision)?.id
        }
    };
    repo.reference(name.as_str(), commit, PreviousValue::Any, "zirbana snapshot")?;
    let epoch = repo.find_commit(revision.unwrap_or(commit))?.time()?.seconds;
    Ok(Snapshot { tree, commit, revision, epoch, entered, submodules, repository: repo.common_dir().to_owned() })
}

#[derive(Debug)]
pub struct Served {
    pub port: u16,
    pub path: String,
    pub accepting: JoinHandle<()>,
}

impl Drop for Served {
    fn drop(&mut self) { self.accepting.abort(); }
}

pub async fn served(repository: &Path) -> io::Result<Served> {
    const PORTS: u16 = 4_096;
    let digest = Hash::hash(fs_err::tokio::canonicalize(repository).await?.as_os_str().as_bytes());
    let port = 32_768 - PORTS + u16::from_be_bytes([digest[0], digest[1]]) % PORTS;
    let socket = TcpSocket::new_v4()?;
    socket.set_reuseport(true)?;
    socket.bind((Ipv4Addr::LOCALHOST, port).into())?;
    let listener = socket.listen(1_024)?;
    let path = repository.file_name().and_then(OsStr::to_str).map(str::to_owned).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a Git folder named in UTF-8"))?;
    let mut base = OsString::from("--base-path=");
    base.push(repository.parent().unwrap_or(repository));
    let repository = repository.to_owned();
    let session = move |stream: TcpStream| {
        stream.set_nonblocking(false)?;
        let output = OwnedFd::from(stream.try_clone()?);
        let input = OwnedFd::from(stream);
        let daemon = ["daemon", "--inetd", "--export-all", "--strict-paths"];
        Command::new("git").args(daemon).arg(&base).arg(&repository).stdin(input).stdout(output).stderr(Stdio::null()).kill_on_drop(true).spawn()
    };
    let accepting = tokio::spawn(async move {
        let mut sessions = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted.and_then(|(stream, _)| session(stream.into_std()?)) {
                    Ok(mut daemon) => drop(sessions.spawn(async move { daemon.wait().await })),
                    Err(error) => tracing::warn!(error = %Report::new(&error), "git daemon took no connection"),
                },
                Some(ended) = sessions.join_next() => match ended.map_err(io::Error::from).flatten() {
                    Ok(_) => {}
                    Err(error) => tracing::warn!(error = %Report::new(&error), "git daemon ended"),
                },
            }
        }
    });
    Ok(Served { port, path, accepting })
}
