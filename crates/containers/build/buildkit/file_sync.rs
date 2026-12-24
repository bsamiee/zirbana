use core::num::NonZero;
use core::ops::ControlFlow;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{io, thread};

use bollard_buildkit_proto::fsutil::types::packet::PacketType;
use bollard_buildkit_proto::fsutil::types::{Packet, Stat};
use bollard_buildkit_proto::moby::filesync::v1::file_sync_server::FileSync;
use fs_err::os::unix::fs::OpenOptionsExt;
use futures::{Stream, StreamExt, TryStreamExt, stream};
use gix::bstr::{BStr, BString, ByteSlice};
use gix::object::tree::EntryKind;
use gix::objs::tree::EntryRef;
use gix::{ObjectId, Repository, ThreadSafeRepository};
use nonempty_collections::NEVec;
use tempfile::TempDir;
use tokio::sync::Semaphore;
use tokio::task;
use tokio_util::task::AbortOnDropHandle;
use tonic::{Response, Status, Streaming};

use crate::definition::CONTEXT;
use crate::source::{Refusal, Snapshot, SourceError, TreeWalk};

// --- [VALUES] --------------------------------------------------------------------------

const IN_FLIGHT_BYTES: u32 = 16 * 1024 * 1024;
const CHUNK: usize = 32 * 1024;

// --- [TYPES] ---------------------------------------------------------------------------

struct SourceFile {
    stat: Stat,
    content: Option<(usize, ObjectId)>,
}

#[derive(Clone)]
pub(super) struct FileTree {
    repositories: Arc<[ThreadSafeRepository]>,
    files: Arc<[SourceFile]>,
}

impl Snapshot {
    pub(crate) async fn checkout(&self, view: TempDir) -> Result<TempDir, SourceError> {
        let tree = FileTree::read(self).await?;
        task::spawn_blocking(move || {
            let mut opened = core::iter::repeat_with(|| None).take(tree.repositories.len()).collect::<Vec<_>>();
            for SourceFile { stat, content } in &*tree.files {
                let file = view.path().join(&stat.path);
                match content {
                    Some((repository, object)) => {
                        let source = tree.repositories.get(*repository).ok_or_else(|| io::Error::other("missing repository handle"))?;
                        let slot = opened.get_mut(*repository).ok_or_else(|| io::Error::other("missing repository slot"))?;
                        let git = slot.get_or_insert_with(|| source.to_thread_local());
                        let blob = git.find_blob(*object)?.take_data();
                        fs_err::OpenOptions::new().create_new(true).write(true).mode(stat.mode).open(file)?.write_all(&blob)?;
                    }
                    None if stat.linkname.is_empty() => fs_err::create_dir(file)?,
                    None => fs_err::os::unix::fs::symlink(&stat.linkname, file)?,
                }
            }
            Ok(view)
        })
        .await
        .map_err(io::Error::from)?
    }
}

impl FileTree {
    pub(super) async fn read(snapshot: &Snapshot) -> Result<Self, SourceError> {
        let snapshot = snapshot.clone();
        let reading = task::spawn_blocking(move || {
            let top = gix::open(snapshot.repository())?.into_sync();
            let git = top.to_thread_local();
            let root = git.find_tree(snapshot.tree())?;
            let prefix = snapshot.prefix();
            let selected = if prefix.as_os_str().is_empty() { root.id } else { root.lookup_entry_by_path(prefix)?.ok_or_else(|| SourceError::Missing { path: prefix.to_owned() })?.object_id() };
            let mut repositories = vec![top];
            let mut entries = Vec::new();
            let mut pending = vec![(BString::default(), 0_usize, selected)];
            while let Some((folder, repository, tree)) = pending.pop() {
                let current = repositories.get(repository).ok_or_else(|| io::Error::other("missing repository handle"))?;
                let (files, submodules) = list(current, repository, tree, folder.as_ref())?;
                entries.extend(files);
                for (path, commit) in submodules {
                    let checkout = snapshot.submodule(&path).ok_or_else(|| SourceError::Refused { paths: NEVec::new((path.clone(), Refusal::Uninitialized)) })?;
                    let nested = gix::open(checkout)?;
                    let committed = nested.find_commit(commit)?.tree_id()?.detach();
                    let next = repositories.len();
                    repositories.push(nested.into_sync());
                    pending.push((path, next, committed));
                }
            }
            entries.sort_unstable_by(|left: &SourceFile, right| Path::new(&left.stat.path).cmp(Path::new(&right.stat.path)));
            Ok(Self { repositories: repositories.into(), files: entries.into() })
        });
        reading.await.map_err(io::Error::from)?
    }

    fn lookup(&self, id: u32) -> Result<(usize, ObjectId, u32), Status> {
        let file = usize::try_from(id).ok().and_then(|index| self.files.get(index));
        let (repository, object, size) =
            file.and_then(|file| file.content.map(|(repository, object)| (repository, object, file.stat.size))).ok_or_else(|| Status::invalid_argument(format!("no source file with ID {id}")))?;
        let cost = u32::try_from(size.max(0)).unwrap_or(u32::MAX).clamp(1, IN_FLIGHT_BYTES);
        Ok((repository, object, cost))
    }
}

#[tonic::async_trait]
impl FileSync for FileTree {
    type DiffCopyStream = impl Stream<Item = Result<Packet, Status>> + Send;
    type TarStreamStream = stream::Empty<Result<Packet, Status>>;

    async fn diff_copy(&self, request: tonic::Request<Streaming<Packet>>) -> Result<Response<Self::DiffCopyStream>, Status> {
        let name = request.metadata().get("dir-name").and_then(|value| value.to_str().ok());
        (name == Some(CONTEXT)).ok_or_else(|| Status::not_found("no such source directory"))?;
        let listing = Arc::clone(&self.files);
        let stats = stream::unfold((listing, 0), async |(files, index)| {
            let file = files.get(index)?;
            Some((Packet { stat: Some(file.stat.clone()), ..Packet::default() }, (files, index + 1)))
        })
        .chain(stream::once(core::future::ready(Packet::default())))
        .map(Ok);
        let parallelism = thread::available_parallelism().map_or(1, NonZero::get).min(8);
        let semaphore = Arc::new(Semaphore::new(usize::try_from(IN_FLIGHT_BYTES).unwrap_or(usize::MAX)));
        let requests = stream::try_unfold((self.clone(), request.into_inner(), semaphore), async |(tree, mut incoming, budget)| {
            let packet = incoming.message().await?.ok_or_else(|| Status::cancelled("source receiver disconnected"))?;
            match PacketType::try_from(packet.r#type) {
                Ok(PacketType::PacketReq) => {
                    let id = packet.id;
                    let (repository, object, cost) = tree.lookup(id)?;
                    let permit = Arc::clone(&budget).acquire_many_owned(cost).await.map_err(|error| Status::internal(error.to_string()))?;
                    let sources = Arc::clone(&tree.repositories);
                    let read = async move {
                        let reading = task::spawn_blocking(move || {
                            let git = sources.get(repository).ok_or_else(|| Status::internal("missing repository handle"))?.to_thread_local();
                            git.find_blob(object).map(|mut blob| blob.take_data()).map_err(|error| Status::data_loss(error.to_string()))
                        });
                        let bytes = AbortOnDropHandle::new(reading).await.map_err(|error| Status::internal(error.to_string()))??;
                        Ok((id, bytes, permit))
                    };
                    Ok(Some((read, (tree, incoming, budget))))
                }
                Ok(PacketType::PacketFin) => Ok(None),
                Ok(PacketType::PacketErr) => Err(Status::aborted(String::from_utf8_lossy_owned(packet.data))),
                Ok(PacketType::PacketStat | PacketType::PacketData) => Err(Status::invalid_argument("unexpected file sync packet")),
                Err(_) => Err(Status::invalid_argument("unknown file sync packet type")),
            }
        });
        let payloads = requests.try_buffered(parallelism).map_ok(|(id, bytes, permit)| {
            let packet = move |data| Ok(Packet { r#type: PacketType::PacketData.into(), id, data, ..Packet::default() });
            let mut source = bytes.into_iter();
            let chunks = core::iter::from_fn(move || match source.len() {
                0 => None,
                1..=CHUNK => Some(packet(core::mem::take(&mut source).collect())),
                _ => Some(packet(source.by_ref().take(CHUNK).collect())),
            });
            stream::iter(chunks).chain(stream::once(async move {
                drop(permit);
                packet(Vec::new())
            }))
        });
        let finish = stream::once(core::future::ready(Ok(Packet { r#type: PacketType::PacketFin.into(), ..Packet::default() })));
        Ok(Response::new(stream::select(stats, payloads.try_flatten().chain(finish))))
    }

    async fn tar_stream(&self, _: tonic::Request<Streaming<Packet>>) -> Result<Response<Self::TarStreamStream>, Status> { Err(Status::unimplemented("this session serves FileSync DiffCopy")) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn list(repository: &ThreadSafeRepository, index: usize, tree: ObjectId, folder: &BStr) -> Result<(Vec<SourceFile>, BTreeMap<BString, ObjectId>), SourceError> {
    let git = repository.to_thread_local();
    let (mut files, mut submodules, mut stopped) = (Vec::new(), BTreeMap::new(), None);
    let within = |path: &BStr| if folder.is_empty() { path.to_owned() } else { BString::from([folder.as_bytes(), b"/", path.as_bytes()].concat()) };
    let mut entry = |path: &BStr, entry: &EntryRef<'_>| -> Result<(), SourceError> {
        let path = within(path);
        let object = entry.oid.to_owned();
        if entry.mode.kind() == EntryKind::Commit {
            files.push(SourceFile { stat: directory(&path)?, content: None });
            submodules.insert(path, object);
            return Ok(());
        }
        files.push(file(&git, index, &path, (entry.mode.kind(), object))?);
        Ok(())
    };
    let observe = |path: &BStr, held: &EntryRef<'_>| match entry(path, held) {
        Ok(()) => ControlFlow::Continue(true),
        Err(failure) => {
            stopped = Some(failure);
            ControlFlow::Break(())
        }
    };
    let walked = git.find_tree(tree)?.traverse().depthfirst(&mut TreeWalk::new(observe)).map_err(SourceError::from);
    stopped.map_or(walked, Err)?;
    Ok((files, submodules))
}

fn file(git: &Repository, repository: usize, path: &BString, (kind, object): (EntryKind, ObjectId)) -> Result<SourceFile, SourceError> {
    const SYMLINK: u32 = 1 << 27;
    Ok(match kind {
        EntryKind::Tree | EntryKind::Commit => SourceFile { stat: directory(path)?, content: None },
        EntryKind::Link => {
            let target = utf8(&git.find_blob(object)?.data)?;
            SourceFile { stat: Stat { path: utf8(path)?, mode: SYMLINK | 0o777, linkname: target, ..Stat::default() }, content: None }
        }
        EntryKind::Blob | EntryKind::BlobExecutable => {
            let mode = if kind == EntryKind::BlobExecutable { 0o755 } else { 0o644 };
            let size = i64::try_from(git.find_header(object)?.size()).map_err(io::Error::other)?;
            SourceFile { stat: Stat { path: utf8(path)?, mode, size, ..Stat::default() }, content: Some((repository, object)) }
        }
    })
}

fn directory(path: &BString) -> Result<Stat, SourceError> {
    const DIRECTORY: u32 = 1 << 31;
    Ok(Stat { path: utf8(path)?, mode: DIRECTORY | 0o755, ..Stat::default() })
}

fn utf8(bytes: &[u8]) -> Result<String, SourceError> { bytes.to_str().map(str::to_owned).map_err(|_| SourceError::NonUtf8 { path: PathBuf::from(bytes.to_str_lossy().into_owned()) }) }
