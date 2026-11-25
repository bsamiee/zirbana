//! The Git driver, row 07 of `docs/ARCHITECTURE.md` section 02.2.
//!
//! A build's input is written in process through `gix` as one tree object of the repository, named by a ref, and served to a builder by `git
//! daemon` on a loopback port (`docs/DESIGN.md` section 09.1, decisions 354 and 358). No `git` program writes anything, and the user's index,
//! branches, and stash stay as they were.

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
use gix::bstr::{BStr, BString};
use gix::date::parse::TimeBuf;
use gix::diff::index::{Action, ChangeRef};
use gix::object::tree::EntryKind;
use gix::progress::Discard;
use gix::refs::transaction::PreviousValue;
use gix::status::UntrackedFiles;
use gix::status::index_worktree::Item;
use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
use gix::status::tree_index::TrackRenames;
use gix::worktree::stack::state::attributes::Source;
use hmac_sha256::Hash;
use tokio::net::TcpSocket;
use tokio::process::Command;
use tokio::task::{self, JoinHandle, JoinSet};

/// Where each snapshot's ref sits, `refs/zirbana/snapshots/<tree>`, which a builder's Git source fetches by name and offers as a "have" on its
/// next fetch (`docs/DESIGN.md` section 09.1).
pub const SNAPSHOTS: &str = "refs/zirbana/snapshots/";

/// A build's input as one tree, with the commit its ref names.
#[derive(Debug)]
pub struct Snapshot {
    /// The tree, whose id names the input on any computer.
    pub tree: ObjectId,
    /// HEAD where the tree is HEAD's, else a commit of the tree whose parent is HEAD, by this computer's author at this time (decision 358).
    pub commit: ObjectId,
    /// HEAD's commit, none in a repository with no commit yet.
    pub revision: Option<ObjectId>,
    /// The committer time of HEAD, or of `commit` in a repository with no commit yet, in seconds, which a build takes as `SOURCE_DATE_EPOCH`
    /// (`docs/DESIGN.md` section 09.1).
    pub epoch: i64,
    /// Each path whose blob enters from the index or the disk in place of HEAD's, with its size, which `plan` and `apply` state.
    pub entered: BTreeMap<BString, u64>,
    /// The repository's own Git folder, which `served` serves.
    pub repository: PathBuf,
}

/// Why a path inside the paths a build reads is refused (`docs/DESIGN.md` section 09.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Unbuilt {
    /// Under large-file storage, whose pointer file a builder's checkout holds in place of its content.
    #[display("is under large-file storage, which a builder checks out as its pointer file")]
    Stored,
    /// A submodule holding work its checked-out commit leaves out.
    #[display("is a submodule holding uncommitted work, which its commit leaves out")]
    Unclean,
}

/// What a snapshot refuses, or fails at.
#[derive(Debug, thiserror::Error)]
pub enum Unsnapped {
    #[error("`{path}` {reason}")]
    Refused { path: BString, reason: Unbuilt },
    #[error(transparent)]
    Git(#[from] gix::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The working tree at `folder` as Git would commit it inside `pathspecs`, every path where none is given, with its ref written.
///
/// It is HEAD's tree with each change the index holds, then each change of the disk inside the pathspecs, cleaned through the repository's
/// filters, which equals the tree `git add -A -- <pathspec>` writes from a copy of the index (decision 354).
pub async fn snapshot(folder: PathBuf, pathspecs: Vec<String>) -> Result<Snapshot, Unsnapped> { task::spawn_blocking(move || written(&folder, &pathspecs)).await.map_err(io::Error::from)? }

fn written(folder: &Path, pathspecs: &[String]) -> Result<Snapshot, Unsnapped> {
    let mut repo = gix::open(folder)?;
    let index = repo.index_or_empty()?;
    let revision = repo.head()?.try_peel_to_id()?.map(gix::Id::detach);
    let head = repo.head_tree_id_or_empty()?.detach();
    let mut editor = repo.edit_tree(head)?;
    let mut entered = BTreeMap::new();
    repo.tree_index_status(&head, &index, None, TrackRenames::Disabled, |change, _, _| {
        let (removed, added) = match change {
            ChangeRef::Addition { location, index: _, entry_mode, id } | ChangeRef::Modification { location, previous_index: _, previous_entry_mode: _, previous_id: _, index: _, entry_mode, id } =>
                (None, Some((location, entry_mode, id))),
            ChangeRef::Deletion { location, index: _, entry_mode: _, id: _ } => (Some(location), None),
            ChangeRef::Rewrite { source_location, location, entry_mode, id, .. } => (Some(source_location), Some((location, entry_mode, id))),
        };
        if let Some(location) = removed {
            editor.remove(location.as_ref())?;
        }
        if let Some((location, mode, id)) = added {
            let kind = mode.to_tree_entry_mode().map_or(EntryKind::Blob, EntryKind::from);
            editor.upsert(location.as_ref(), kind, id.as_ref())?;
            entered.insert(location.into_owned(), repo.find_header(id.as_ref())?.size());
        }
        Ok(Action::Continue(()))
    })?;
    let capabilities = repo.filesystem_options()?;
    // The kind a disk file takes: without `core.fileMode` its index entry's executable bit, or none for a new file, and without `core.symlinks`
    // a tracked link stays a link, since gix's filter pipeline reads both from the disk (decision 354).
    let kept = |kind, entry: Option<gix::index::entry::Mode>| {
        let tracked = entry.and_then(|mode| mode.to_tree_entry_mode()).map(EntryKind::from);
        match (kind, tracked) {
            (EntryKind::Blob, Some(EntryKind::Link)) if !capabilities.symlink => EntryKind::Link,
            (EntryKind::Blob | EntryKind::BlobExecutable, tracked) if !capabilities.executable_bit => tracked.filter(|&mode| mode == EntryKind::BlobExecutable).unwrap_or(EntryKind::Blob),
            (kind, _) => kind,
        }
    };
    let (mut pipeline, _) = repo.filter_pipeline(None)?;
    let patterns = pathspecs.iter().map(|pathspec| BString::from(pathspec.as_str())).collect::<Vec<_>>();
    let mut added = Vec::new();
    for item in repo.status(Discard)?.untracked_files(UntrackedFiles::Files).index_worktree_rewrites(None).into_index_worktree_iter(patterns.clone())? {
        let (path, entry) = match item? {
            Item::Modification { entry: _, entry_index: _, rela_path, status: EntryStatus::Change(Change::Removed) } => {
                editor.remove(&rela_path)?;
                entered.remove(&rela_path);
                continue;
            }
            Item::Modification { entry: _, entry_index: _, rela_path, status: EntryStatus::Change(Change::SubmoduleModification(status)) } => {
                if status.changes.is_some_and(|changes| !changes.is_empty()) {
                    return Err(Unsnapped::Refused { path: rela_path, reason: Unbuilt::Unclean });
                }
                (rela_path, None)
            }
            Item::Modification {
                entry,
                entry_index: _,
                rela_path,
                status: EntryStatus::Change(Change::Modification { .. } | Change::Type { .. }) | EntryStatus::IntentToAdd | EntryStatus::Conflict { .. },
            } => (rela_path, Some(entry.mode)),
            Item::DirectoryContents { entry, collapsed_directory_status: _ } if entry.status == gix::dir::entry::Status::Untracked => {
                added.push(entry.rela_path.clone());
                (entry.rela_path, None)
            }
            Item::Modification { entry: _, entry_index: _, rela_path: _, status: EntryStatus::NeedsUpdate(_) } | Item::DirectoryContents { entry: _, collapsed_directory_status: _ } => continue,
            Item::Rewrite { source, dirwalk_entry, .. } => {
                editor.remove(source.rela_path())?;
                added.push(dirwalk_entry.rela_path.clone());
                (dirwalk_entry.rela_path, None)
            }
        };
        if let Some((id, kind, metadata)) = pipeline.worktree_file_to_object(path.as_ref(), &index)? {
            editor.upsert(&path, kept(kind, entry), id)?;
            entered.insert(path, metadata.len());
        } else {
            editor.remove(&path)?;
            entered.remove(&path);
        }
    }
    // A path under large-file storage inside the pathspecs, tracked or added, refused by its `filter` attribute.
    let mut attributes = repo.attributes_only(&index, Source::WorktreeThenIdMapping)?;
    let mut filter = attributes.selected_attribute_matches(["filter"]);
    let mut pathspec = repo.pathspec(true, &patterns, true, &index, Source::WorktreeThenIdMapping)?;
    let tracked = pathspec.index_entries_with_paths(&index).into_iter().flatten().map(|(path, _)| path);
    for path in tracked.chain(added.iter().map(AsRef::<BStr>::as_ref)) {
        let platform = attributes.at_entry(path, None)?;
        if platform.matching_attributes(&mut filter) && filter.iter_selected().any(|matched| matched.assignment.state == gix::attrs::StateRef::Value("lfs".into())) {
            return Err(Unsnapped::Refused { path: path.to_owned(), reason: Unbuilt::Stored });
        }
    }
    let tree = editor.write()?.detach();
    // HEAD for HEAD's own tree, the commit the ref already names where its parent is HEAD, so one tree keeps one commit and a builder's cache
    // its key, else a new one by this computer's author (decision 358).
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
    Ok(Snapshot { tree, commit, revision, epoch, entered, repository: repo.common_dir().to_owned() })
}

/// `git daemon` serving one repository on a loopback port of this computer for as long as this value lives.
///
/// Each connection takes a daemon of its own in its `--inetd` form over the connection's socket, and dropping this value closes the port and
/// ends each daemon.
#[derive(Debug)]
pub struct Served {
    /// The loopback port, the repository's own across commands (decision 578).
    pub port: u16,
    /// The repository's path in a `git://` URL of that port.
    pub path: String,
    /// The task that takes each connection, which a drop of this value aborts.
    pub accepting: JoinHandle<()>,
}

impl Drop for Served {
    fn drop(&mut self) { self.accepting.abort(); }
}

/// Serves the Git folder `repository` that `snapshot` names, and no other repository of this computer.
///
/// Its port is the repository's own across commands, since a builder keeps one repository per remote URL, port included, and a URL of a port
/// drawn per command fetches the whole snapshot at every build (decision 578). It is one of the 4,096 ports below the ephemeral ranges of
/// Linux, 32768 to 60999, and macOS, 49152 to 65535, so no outgoing connection holds it, chosen by the SHA-256 of the Git folder's path. Two
/// commands of one repository share it, each listening with `SO_REUSEPORT`, and a port another program holds is refused as `AddrInUse`.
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
    // One `git daemon --inetd` on a connection's socket, which it reads and writes as its standard input and output.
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
