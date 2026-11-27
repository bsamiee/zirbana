use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use core::ops::Range;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::error::Report;
use std::ffi::{OsStr, OsString};
use std::io;
use std::net::TcpStream;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf, StripPrefixError};
use std::process::{Output, Stdio};

use futures::future;
use gix::bstr::{BStr, BString, ByteSlice as _};
use gix::config::tree::Core;
use gix::date::parse::TimeBuf;
use gix::diff::index::Action;
use gix::index::entry::Stage;
use gix::object::tree::EntryKind;
use gix::object::tree::diff::ChangeDetached;
use gix::progress::Discard;
use gix::refs::transaction::PreviousValue;
use gix::status::UntrackedFiles;
use gix::status::index_worktree::Item;
use gix::status::plumbing::index_as_worktree::{Change, EntryStatus};
use gix::status::tree_index::TrackRenames;
use gix::submodule::Status;
use gix::submodule::config::Ignore;
use gix::url::Scheme;
use gix::worktree::stack::state::attributes::Source;
use gix::{ObjectId, Repository};
use hmac_sha256::Hash;
use nonempty_collections::NEVec;
use tokio::net::{TcpListener, TcpSocket};
use tokio::process::Command;
use tokio::runtime::Handle;
use tokio::task::{self, JoinSet};
use tokio::time;
use tokio::time::error::Elapsed;
use tokio_util::task::AbortOnDropHandle;
use zirbana_planner::folder::{Own, kept};
use zirbana_store::written;
use zirbana_types::Scope;

use crate::{Call, DriverError, Unbuilt, ssh};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const SNAPSHOTS: &str = "refs/zirbana/snapshots/";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Snapshot {
    pub tree: ObjectId,
    pub commit: ObjectId,
    pub revision: Option<ObjectId>,
    pub epoch: i64,
    pub entered: BTreeMap<BString, Entered>,
    pub submodules: bool,
    pub prefix: PathBuf,
    pub repository: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entered {
    Blob { size: u64 },
    Commit { id: ObjectId },
}

#[derive(Debug)]
pub struct Served {
    pub port: u16,
    pub path: String,
    pub accepting: AbortOnDropHandle<()>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn snapshot(home: &Path, folder: &Path, pathspecs: Vec<String>) -> Result<Snapshot, DriverError> {
    fn mapped(repo: &Repository) -> Result<BTreeMap<BString, gix::Submodule<'_>>, gix::Error> { repo.submodules()?.into_iter().flatten().map(|module| Ok((module.path()?, module))).collect() }
    fn stated(repo: &Repository, kind: EntryKind, id: ObjectId) -> Result<Entered, gix::Error> {
        match kind {
            EntryKind::Commit => Ok(Entered::Commit { id }),
            EntryKind::Blob | EntryKind::BlobExecutable | EntryKind::Link | EntryKind::Tree => Ok(Entered::Blob { size: repo.find_header(id)?.size() }),
        }
    }
    async fn jujutsu(root: &Path) -> Result<(ObjectId, Vec<(BString, Unbuilt)>, PathBuf), DriverError> {
        let said = async |arguments: &[&str]| {
            let (command, output) = ran(Command::new("jj").arg("--repository").arg(root).args(arguments)).await?;
            if output.status.success() { Ok(output.stdout) } else { Err(DriverError::Failed { command, output }) }
        };
        let working = said(&["log", "--revisions", "@", "--no-graph", "--template", r#"commit_id ++ conflicted_files().map(|file| "\0" ++ file.path()).join("")"#]).await?;
        let store = said(&["--ignore-working-copy", "git", "root"]).await?;
        let (commit, conflicted) = match working.split_once_str("\0") {
            Some((commit, paths)) => (commit, paths.split(|&byte| byte == 0).map(|path| (BString::from(path), Unbuilt::Conflicted)).collect()),
            None => (working.as_slice(), Vec::new()),
        };
        Ok((ObjectId::from_hex(commit.trim_ascii())?, conflicted, root.join(OsStr::from_bytes(store.trim_ascii_end()))))
    }
    fn discovered(folder: &Path, keeping: &Path) -> Result<(Repository, PathBuf), DriverError> {
        let found = match gix::discover(folder) {
            Ok(repo) => Some(repo),
            Err(error) if error.is_not_found() => None,
            Err(error) => return Err(error.into()),
        };
        let root = found.as_ref().and_then(Repository::workdir).map(fs_err::canonicalize).transpose()?;
        match (found, root.as_deref().map(|top| folder.strip_prefix(top))) {
            (Some(repo), Some(Ok(within))) => Ok((repo, within.to_owned())),
            (Some(_), Some(Err(StripPrefixError { .. })) | None) | (None, _) => Ok((walked(folder, keeping)?, PathBuf::new())),
        }
    }
    fn walked(folder: &Path, keeping: &Path) -> Result<Repository, DriverError> {
        if !fs_err::exists(keeping)? {
            let parent = keeping.parent().unwrap_or(keeping);
            fs_err::create_dir_all(parent)?;
            let staged = tempfile::tempdir_in(parent)?;
            let file = gix::init_bare(staged.path())?.common_dir().join("config");
            let mut config = gix::config::File::from_path_no_includes(file.clone(), gix::config::Source::Local)?;
            config.set_raw_value(&Core::BARE, "false")?;
            config.set_raw_value(&Core::WORKTREE, folder.as_os_str().as_bytes().as_bstr())?;
            written(&file, fs_err::metadata(&file)?.permissions(), config.to_bstring().as_slice())?;
            match fs_err::rename(staged.path(), keeping) {
                Ok(()) => {}
                Err(error) if matches!(error.kind(), io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::AlreadyExists) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(gix::open(keeping)?)
    }
    fn edited(
        repo: &Repository,
        index: &gix::index::State,
        pathspec: &mut gix::Pathspec<'_>,
        patterns: Vec<BString>,
        head: ObjectId,
        modules: &BTreeMap<BString, gix::Submodule<'_>>,
    ) -> Result<(ObjectId, BTreeMap<BString, Entered>, Vec<(BString, Unbuilt)>), DriverError> {
        let mut attributes = repo.attributes_only(index, Source::WorktreeThenIdMapping)?;
        let mut filter = attributes.selected_attribute_matches(["filter"]);
        let mut stored = |path: &BStr| {
            let lfs = |matched: gix::attrs::search::Match<'_>| matched.assignment.state == gix::attrs::StateRef::Value("lfs".into());
            Ok::<_, gix::Error>(attributes.at_entry(path, None)?.matching_attributes(&mut filter) && filter.iter_selected().any(lfs))
        };
        let unbuilt = index.entries().iter().map(|entry| {
            let path = entry.path(index);
            let reason = match (pathspec.is_included(path, Some(entry.mode.is_submodule())), entry.stage()) {
                (true, _) => stored(path)?.then_some(Unbuilt::Stored),
                (false, Stage::Unconflicted) => None,
                (false, Stage::Base | Stage::Ours | Stage::Theirs) => Some(Unbuilt::Unmerged),
            };
            Ok::<_, gix::Error>(reason.map(|reason| (path.to_owned(), reason)))
        });
        let mut refused = unbuilt.filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
        refused.dedup();
        let mut editor = repo.edit_tree(head)?;
        let mut entered = BTreeMap::new();
        repo.tree_index_status(&head, index, None, TrackRenames::Disabled, |change, _, _| {
            let Some((location, _, mode, id)) = change.rhs_fields() else {
                editor.remove(change.location())?;
                return Ok(Action::Continue(()));
            };
            let kind = mode.to_tree_entry_mode().map_or(EntryKind::Blob, EntryKind::from);
            editor.upsert(location, kind, id)?;
            entered.insert(location.to_owned(), stated(repo, kind, id.to_owned())?);
            Ok(Action::Continue(()))
        })?;
        let capabilities = repo.filesystem_options()?;
        let moded = |kind, entry: Option<gix::index::entry::Mode>| {
            let tracked = entry.and_then(|mode| mode.to_tree_entry_mode()).map(EntryKind::from);
            match (kind, tracked) {
                (EntryKind::Blob, Some(EntryKind::Link)) if !capabilities.symlink => EntryKind::Link,
                (EntryKind::Blob | EntryKind::BlobExecutable, tracked) if !capabilities.executable_bit => tracked.filter(|&mode| mode == EntryKind::BlobExecutable).unwrap_or(EntryKind::Blob),
                (kind, _) => kind,
            }
        };
        let ignored = modules.iter().filter_map(|(path, module)| module.ignore().map(|ignore| matches!(ignore, Some(Ignore::All)).then_some(path)).transpose()).collect::<Result<BTreeSet<_>, _>>()?;
        let (mut pipeline, _) = repo.filter_pipeline(None)?;
        let submodules = gix::status::Submodule::Given { ignore: Ignore::None, check_dirty: false };
        for item in repo.status(Discard)?.untracked_files(UntrackedFiles::Files).index_worktree_submodules(submodules).index_worktree_rewrites(None).into_index_worktree_iter(patterns)? {
            let (path, entry) = match item? {
                Item::Modification {
                    entry: _,
                    entry_index: _,
                    rela_path,
                    status: EntryStatus::Change(Change::SubmoduleModification(Status { state: _, index_id: _, checked_out_head_id: Some(id), changes })),
                } if changes.as_ref().is_none_or(Vec::is_empty) && !ignored.contains(&rela_path) => {
                    editor.upsert(&rela_path, EntryKind::Commit, id)?;
                    entered.insert(rela_path, Entered::Commit { id });
                    continue;
                }
                Item::Modification {
                    entry: _,
                    entry_index: _,
                    rela_path,
                    status: EntryStatus::Change(Change::SubmoduleModification(Status { state: _, index_id: _, checked_out_head_id, changes })),
                } if checked_out_head_id.is_none() || changes.as_ref().is_some_and(|listed| !listed.is_empty()) => {
                    refused.push((rela_path, Unbuilt::Unclean));
                    continue;
                }
                Item::Modification {
                    entry,
                    entry_index: _,
                    rela_path,
                    status: EntryStatus::Change(Change::Removed | Change::Modification { .. } | Change::Type { .. }) | EntryStatus::IntentToAdd | EntryStatus::Conflict { .. },
                } => (rela_path, Some(entry.mode)),
                Item::DirectoryContents { entry, collapsed_directory_status: _ } if entry.status == gix::dir::entry::Status::Untracked => (entry.rela_path, None),
                Item::Modification { entry: _, entry_index: _, rela_path: _, status: EntryStatus::NeedsUpdate(_) | EntryStatus::Change(Change::SubmoduleModification(_)) }
                | Item::DirectoryContents { entry: _, collapsed_directory_status: _ }
                | Item::Rewrite { .. } => continue,
            };
            if entry.is_none() && stored(path.as_bstr())? {
                refused.push((path, Unbuilt::Stored));
                continue;
            }
            let Some((id, kind, _)) = pipeline.worktree_file_to_object(path.as_ref(), index)? else {
                editor.remove(&path)?;
                entered.remove(&path);
                continue;
            };
            editor.upsert(&path, moded(kind, entry), id)?;
            entered.insert(path, stated(repo, kind, id)?);
        }
        Ok((editor.write()?.detach(), entered, refused))
    }
    fn worked(repo: &Repository, head: ObjectId, working: ObjectId) -> Result<(ObjectId, BTreeMap<BString, Entered>), DriverError> {
        let tree = repo.find_commit(working)?.tree_id()?.detach();
        let changes = repo.diff_tree_to_tree(&repo.find_tree(head)?, &repo.find_tree(tree)?, gix::diff::Options::default())?;
        let entered = changes.into_iter().filter_map(|change| match change {
            ChangeDetached::Addition { location, relation: _, entry_mode, id } | ChangeDetached::Modification { location, previous_entry_mode: _, previous_id: _, entry_mode, id } =>
                entry_mode.is_no_tree().then(|| stated(repo, entry_mode.kind(), id).map(|taken| (location, taken))),
            ChangeDetached::Deletion { .. } | ChangeDetached::Rewrite { .. } => None,
        });
        Ok((tree, entered.collect::<Result<_, gix::Error>>()?))
    }
    fn linked(
        repo: &Repository,
        tree: ObjectId,
        pathspec: &mut gix::Pathspec<'_>,
        modules: &BTreeMap<BString, gix::Submodule<'_>>,
    ) -> Result<(bool, Vec<(BString, Unbuilt)>, BTreeMap<BString, Vec<BString>>), DriverError> {
        fn children(repository: &Repository, tree: ObjectId, modules: &BTreeMap<BString, gix::Submodule<'_>>) -> Result<Vec<(BString, gix::Url, Option<Repository>, ObjectId)>, gix::Error> {
            let held = repository.find_tree(tree)?;
            let Some(object) = held.find_entry(".gitmodules").map(|entry| entry.object()).transpose()? else {
                return Ok(Vec::new());
            };
            let file = gix::submodule::File::from_bytes(&object.data, None::<PathBuf>, &gix::config::File::default())?;
            let gitlinks = file.names().map(|name| {
                let path = file.path(name)?;
                let gitlink = held.lookup_entry(path.split(|&byte| byte == b'/'))?.filter(|entry| entry.mode().is_commit());
                gitlink.map(|entry| Ok::<_, gix::Error>((path.clone(), file.url(name)?, modules.get(&path).map(gix::Submodule::open).transpose()?.flatten(), entry.object_id()))).transpose()
            });
            gitlinks.filter_map(Result::transpose).collect()
        }
        let top = children(repo, tree, modules)?.into_iter().filter(|(path, _, _, _)| pathspec.is_included(path.as_bstr(), Some(true)));
        let mut pending = top.map(|(path, address, opened, gitlink)| (path, address, opened, gitlink, None)).collect::<VecDeque<_>>();
        let submodules = !pending.is_empty();
        let (mut refused, mut remotes, mut seen) = (Vec::new(), BTreeMap::<BString, Vec<BString>>::new(), HashSet::new());
        while let Some((path, address, opened, gitlink, base)) = pending.pop_front() {
            let relative = matches!(address.scheme, Scheme::File) && Path::new(OsStr::from_bytes(&address.path)).is_relative();
            let resolved = base.filter(|_| relative).map(|superproject: gix::Url| {
                url::Url::parse(&format!("{}/", superproject.to_bstring().to_str_lossy().trim_end_matches('/'))).and_then(|parent| parent.join(&address.path.to_str_lossy()))
            });
            let reached = match (&address.scheme, resolved) {
                (_, _) if address.to_bstring().contains(&0) => Err(Unbuilt::Nul),
                (Scheme::Http | Scheme::Https | Scheme::Git, _) => Ok(address),
                (_, Some(Ok(joined))) => Ok(gix::url::parse(joined.as_str())?),
                (_, Some(Err(source))) => Err(Unbuilt::Unresolved(source)),
                (Scheme::File | Scheme::Ssh | Scheme::Ext | Scheme::Helper(_) | Scheme::HelperUrl(_), None) => Err(Unbuilt::Unreached),
            };
            let remote = match reached {
                Ok(remote) => remote,
                Err(reason) => {
                    refused.push((path, reason));
                    continue;
                }
            };
            remotes.entry(remote.to_bstring()).or_default().push(path.clone());
            let Some(nested) = opened.filter(|_| seen.insert(gitlink)) else { continue };
            let Some(object) = nested.try_find_object(gitlink)? else { continue };
            let below = object.try_into_commit()?.tree_id()?.detach();
            let beneath = mapped(&nested)?;
            let inner = children(&nested, below, &beneath)?.into_iter().map(|(within, located, checkout, held)| {
                let joined = BString::from([path.as_slice(), b"/", within.as_slice()].concat());
                (joined, located, checkout, held, Some(remote.clone()))
            });
            pending.extend(inner);
        }
        Ok((submodules, refused, remotes))
    }
    async fn reached(remote: &BStr) -> Result<bool, DriverError> {
        const ASKED: Duration = Duration::from_secs(30);
        let asking = tempfile::tempdir()?;
        let asked = asking.path().join("asked");
        let mut helper = OsString::from("credential.helper=!f() { : > ");
        helper.push(ssh::spoken([asked.as_os_str()]));
        helper.push("; echo quit=1; }; f");
        let mut command = Command::new("git");
        command.args(["-c", "credential.helper=", "-c"]).arg(helper).arg("ls-remote").arg(OsStr::from_bytes(remote)).arg("HEAD").current_dir(asking.path());
        command.env("GIT_TERMINAL_PROMPT", "0").env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1").env_remove("GIT_ASKPASS");
        let answered = time::timeout(ASKED, ran(&mut command)).await;
        let (line, output) = match answered {
            Ok(finished) => finished?,
            Err(Elapsed { .. }) => return Err(DriverError::Stalled { call: Call::Command { command: spelled(&command) }, within: ASKED }),
        };
        match (output.status.success(), fs_err::tokio::try_exists(&asked).await?) {
            (true, _) => Ok(true),
            (false, true) => Ok(false),
            (false, false) => Err(DriverError::Failed { command: line, output }),
        }
    }
    fn named(repo: &mut Repository, tree: ObjectId, head: ObjectId, revision: Option<ObjectId>, working: Option<ObjectId>) -> Result<ObjectId, DriverError> {
        let name = format!("{SNAPSHOTS}{tree}");
        let previous = repo.try_find_reference(name.as_str())?.map(|mut reference| reference.peel_to_commit()).transpose()?;
        let standing = previous.filter(|commit| commit.parent_ids().map(gix::Id::detach).eq(revision)).map(|commit| commit.id);
        let commit = match (revision, standing.or(working)) {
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
        Ok(commit)
    }
    let folder = fs_err::tokio::canonicalize(folder).await?;
    let keeping = kept(Scope::User, home, Own::Snapshot { key: &hex::encode(Hash::hash(folder.as_os_str().as_bytes())) });
    let handle = Handle::current();
    task::spawn_blocking(move || -> Result<Snapshot, DriverError> {
        let workspace = folder.ancestors().find_map(|root| match (fs_err::metadata(root.join(".jj")), folder.strip_prefix(root)) {
            (Ok(found), Ok(within)) if found.is_dir() => Some(Ok((root, within))),
            (Err(absent), _) if absent.kind() == io::ErrorKind::NotFound => None,
            (Err(error), _) => Some(Err(error)),
            (Ok(_), Ok(_) | Err(StripPrefixError { .. })) => None,
        });
        let said = workspace.transpose()?.map(|(root, within)| handle.block_on(jujutsu(root)).map(|answer| (within, answer))).transpose()?;
        let (mut repo, within, working, conflicted) = match said {
            Some((within, (working, conflicted, store))) => (gix::open(store)?, within.to_owned(), Some(working), conflicted),
            None => discovered(&folder, &keeping).map(|(repo, within)| (repo, within, None, Vec::new()))?,
        };
        let revision = match working {
            Some(working) => repo.find_commit(working)?.parent_ids().next().map(gix::Id::detach),
            None => repo.head()?.try_peel_to_id()?.map(gix::Id::detach),
        };
        let head = revision.map(|parent| repo.find_commit(parent).and_then(|commit| commit.tree_id()).map(gix::Id::detach)).transpose()?.unwrap_or_else(|| ObjectId::empty_tree(repo.object_hash()));
        let index = repo.index_or_empty()?;
        let whole = (pathspecs.is_empty() && !within.as_path().is_empty()).then_some(within.as_path());
        let scoped = iter::chain(whole.map(Path::to_path_buf), pathspecs.iter().map(|pathspec| within.join(pathspec)));
        let patterns = scoped.map(|path| BString::from([b":(top)".as_slice(), path.as_os_str().as_bytes()].concat())).collect::<Vec<_>>();
        let mut pathspec = repo.pathspec(false, &patterns, true, &index, Source::WorktreeThenIdMapping)?;
        let modules = mapped(&repo)?;
        let (tree, entered, mut refused) = match working {
            Some(working) => worked(&repo, head, working).map(|(tree, entered)| (tree, entered, conflicted))?,
            None => edited(&repo, &index, &mut pathspec, patterns, head, &modules)?,
        };
        let (submodules, unreached, remotes) = linked(&repo, tree, &mut pathspec, &modules)?;
        let answers = handle.block_on(future::join_all(remotes.keys().map(|remote| reached(remote.as_bstr()))));
        let answered = iter::zip(remotes.into_values(), answers).map(|(paths, answer)| answer.map(|reaches| (paths, reaches))).collect::<Result<Vec<_>, _>>()?;
        let unanswered = answered.into_iter().filter(|&(_, reaches)| !reaches).flat_map(|(paths, _)| paths).map(|path| (path, Unbuilt::Unreached));
        refused.extend(iter::chain(unreached, unanswered));
        if let Some(refused) = NEVec::try_from_vec(refused) {
            return Err(DriverError::Unsnapped { refused });
        }
        let commit = named(&mut repo, tree, head, revision, working)?;
        let epoch = repo.find_commit(revision.unwrap_or(commit))?.time()?.seconds;
        Ok(Snapshot { tree, commit, revision, epoch, entered, submodules, prefix: within, repository: repo.common_dir().to_owned() })
    })
    .await
    .map_err(io::Error::from)?
}

pub async fn served(snapshot: &Snapshot) -> Result<Served, DriverError> {
    const PORTS: Range<u16> = 28_672..32_768;
    const ASKED: Duration = Duration::from_secs(5);
    async fn accepted(listener: TcpListener, repository: PathBuf) {
        let mut interpolated = OsString::from("--interpolated-path=");
        interpolated.push(OsStr::from_bytes(&repository.as_os_str().as_bytes().replace("%", "%%")));
        let session = |stream: TcpStream| {
            stream.set_nonblocking(false)?;
            let output = OwnedFd::from(stream.try_clone()?);
            let daemon = ["daemon", "--inetd", "--export-all", "--strict-paths"];
            Command::new("git").args(daemon).arg(&interpolated).arg(&repository).stdin(OwnedFd::from(stream)).stdout(output).stderr(Stdio::null()).kill_on_drop(true).spawn()
        };
        let mut sessions = JoinSet::new();
        loop {
            tokio::select! {
                connection = listener.accept() => match connection.and_then(|(stream, _)| session(stream.into_std()?)) {
                    Ok(mut daemon) => {
                        sessions.spawn(async move { daemon.wait().await });
                    }
                    Err(error) => tracing::warn!(error = %Report::new(&error), "git daemon took no connection"),
                },
                Some(ended) = sessions.join_next() => match ended.map_err(io::Error::from).flatten() {
                    Ok(_) => {}
                    Err(error) => tracing::warn!(error = %Report::new(&error), "git daemon ended"),
                },
            }
        }
    }
    let repository = fs_err::tokio::canonicalize(&snapshot.repository).await?;
    let digest = Hash::hash(repository.as_os_str().as_bytes());
    let drawn = usize::from(u16::from_be_bytes([digest[0], digest[1]])) % PORTS.len();
    let path = hex::encode(digest);
    for port in PORTS.cycle().skip(drawn).take(PORTS.len()) {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A port whose connect hangs past `ASKED` is held by a listener that answers no one, so the daemon takes the next port"))]
        let held = match time::timeout(ASKED, tokio::net::TcpStream::connect(address)).await {
            Ok(Err(error)) if error.kind() == io::ErrorKind::ConnectionRefused => false,
            Ok(Ok(_)) | Err(Elapsed { .. }) => true,
            Ok(Err(error)) => return Err(error.into()),
        };
        if held {
            continue;
        }
        let socket = TcpSocket::new_v4()?;
        socket.set_reuseaddr(true)?;
        let listener = match socket.bind(address).and_then(|()| socket.listen(1_024)) {
            Ok(listener) => listener,
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => continue,
            Err(error) => return Err(error.into()),
        };
        let accepting = AbortOnDropHandle::new(tokio::spawn(accepted(listener, repository)));
        return Ok(Served { port, path, accepting });
    }
    Err(io::Error::from(io::ErrorKind::AddrInUse).into())
}

fn spelled(command: &Command) -> String {
    let invoked = command.as_std();
    ssh::spoken(iter::chain([invoked.get_program()], invoked.get_args())).display().to_string()
}

async fn ran(command: &mut Command) -> Result<(String, Output), DriverError> {
    let line = spelled(command);
    match command.stdin(Stdio::null()).kill_on_drop(true).output().await {
        Ok(output) => Ok((line, output)),
        Err(source) => Err(DriverError::Unrun { command: line, source }),
    }
}
