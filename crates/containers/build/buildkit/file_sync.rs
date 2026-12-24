use core::ops::ControlFlow;
use std::collections::BTreeMap;
use std::io;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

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
use tokio::task;
use tonic::{Response, Status, Streaming};

use crate::definition::CONTEXT;
use crate::source::{Refusal, Snapshot, SourceError, TreeWalk};

// --- [TYPES] ---------------------------------------------------------------------------

struct SourceFile {
    stat: Stat,
    content: Option<(Arc<ThreadSafeRepository>, ObjectId)>,
}

#[derive(Clone)]
pub(super) struct FileTree(Arc<[SourceFile]>);

impl Snapshot {
    pub(crate) async fn checkout(&self, view: TempDir) -> Result<TempDir, SourceError> {
        let files = FileTree::read(self).await?;
        task::spawn_blocking(move || {
            for SourceFile { stat, content } in &*files.0 {
                let file = view.path().join(&stat.path);
                match content {
                    Some((repository, object)) => {
                        let blob = repository.to_thread_local().find_blob(*object)?.take_data();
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
            let top = Arc::new(gix::open(snapshot.repository())?.into_sync());
            let git = top.to_thread_local();
            let root = git.find_tree(snapshot.tree())?;
            let prefix = snapshot.prefix();
            let selected = if prefix.as_os_str().is_empty() { root.id } else { root.lookup_entry_by_path(prefix)?.ok_or_else(|| SourceError::Missing { path: prefix.to_owned() })?.object_id() };
            let mut entries = Vec::new();
            let mut pending = vec![(BString::default(), top, selected)];
            while let Some((folder, repository, tree)) = pending.pop() {
                let (files, submodules) = list(&repository, tree, folder.as_ref())?;
                entries.extend(files);
                for (path, commit) in submodules {
                    let checkout = snapshot.submodule(&path).ok_or_else(|| SourceError::Refused { paths: NEVec::new((path.clone(), Refusal::Uninitialized)) })?;
                    let nested = gix::open(checkout)?;
                    let committed = nested.find_commit(commit)?.tree_id()?.detach();
                    pending.push((path, Arc::new(nested.into_sync()), committed));
                }
            }
            entries.sort_unstable_by(|left: &SourceFile, right| Path::new(&left.stat.path).cmp(Path::new(&right.stat.path)));
            Ok(Self(entries.into()))
        });
        reading.await.map_err(io::Error::from)?
    }

    async fn open(&self, id: u32) -> Result<Vec<u8>, Status> {
        let file = usize::try_from(id).ok().and_then(|index| self.0.get(index)).and_then(|file| file.content.clone());
        let (repository, object) = file.ok_or_else(|| Status::invalid_argument(format!("no source file with ID {id}")))?;
        let reading = task::spawn_blocking(move || Ok::<_, gix::Error>(repository.to_thread_local().find_blob(object)?.take_data()));
        reading.await.map_err(|error| Status::internal(error.to_string()))?.map_err(|error| Status::data_loss(error.to_string()))
    }
}

#[tonic::async_trait]
impl FileSync for FileTree {
    type DiffCopyStream = impl Stream<Item = Result<Packet, Status>> + Send;
    type TarStreamStream = stream::Empty<Result<Packet, Status>>;

    async fn diff_copy(&self, request: tonic::Request<Streaming<Packet>>) -> Result<Response<Self::DiffCopyStream>, Status> {
        let name = request.metadata().get("dir-name").and_then(|value| value.to_str().ok());
        (name == Some(CONTEXT)).ok_or_else(|| Status::not_found("no such source directory"))?;
        let listing = Arc::clone(&self.0);
        let directory = self.clone();
        let stats = stream::unfold((listing, 0), async |(files, index)| {
            let file = files.get(index)?;
            Some((Packet { stat: Some(file.stat.clone()), ..Packet::default() }, (files, index + 1)))
        })
        .chain(stream::once(core::future::ready(Packet::default())))
        .map(Ok);
        let packets = stream::try_unfold(Some((directory, request.into_inner())), async |state| {
            let Some((tree, mut incoming)) = state else { return Ok(None) };
            let packet = incoming.message().await?.ok_or_else(|| Status::cancelled("source receiver disconnected"))?;
            match PacketType::try_from(packet.r#type) {
                Ok(PacketType::PacketReq) => {
                    let id = packet.id;
                    let bytes = tree.open(id).await?;
                    Ok(Some(((id, bytes, PacketType::PacketData), Some((tree, incoming)))))
                }
                Ok(PacketType::PacketFin) => Ok(Some(((0, Vec::new(), PacketType::PacketFin), None))),
                Ok(PacketType::PacketErr) => Err(Status::aborted(String::from_utf8_lossy_owned(packet.data))),
                Ok(PacketType::PacketStat | PacketType::PacketData) => Err(Status::invalid_argument("unexpected file sync packet")),
                Err(_) => Err(Status::invalid_argument("unknown file sync packet type")),
            }
        });
        let payloads = packets.map_ok(|(id, bytes, kind)| {
            const CHUNK: usize = 32 * 1024;
            let mut payload = bytes.into_iter();
            let chunks =
                core::iter::from_fn(move || (!payload.as_slice().is_empty()).then(|| Ok(Packet { r#type: kind.into(), id, data: payload.by_ref().take(CHUNK).collect(), ..Packet::default() })));
            stream::iter(chunks.chain([Ok(Packet { r#type: kind.into(), id, ..Packet::default() })]))
        });
        Ok(Response::new(stream::select(stats, payloads.try_flatten())))
    }

    async fn tar_stream(&self, _: tonic::Request<Streaming<Packet>>) -> Result<Response<Self::TarStreamStream>, Status> { Err(Status::unimplemented("this session serves FileSync DiffCopy")) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn list(repository: &Arc<ThreadSafeRepository>, tree: ObjectId, folder: &BStr) -> Result<(Vec<SourceFile>, BTreeMap<BString, ObjectId>), SourceError> {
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
        files.push(file(&git, repository, &path, (entry.mode.kind(), object))?);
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

fn file(git: &Repository, repository: &Arc<ThreadSafeRepository>, path: &BString, (kind, object): (EntryKind, ObjectId)) -> Result<SourceFile, SourceError> {
    const SYMLINK: u32 = 1 << 27;
    let content = Some((Arc::clone(repository), object));
    Ok(match kind {
        EntryKind::Tree | EntryKind::Commit => SourceFile { stat: directory(path)?, content: None },
        EntryKind::Link => {
            let target = utf8(&git.find_blob(object)?.data)?;
            SourceFile { stat: Stat { path: utf8(path)?, mode: SYMLINK | 0o777, linkname: target, ..Stat::default() }, content: None }
        }
        EntryKind::Blob | EntryKind::BlobExecutable => {
            let mode = if kind == EntryKind::BlobExecutable { 0o755 } else { 0o644 };
            let size = i64::try_from(git.find_header(object)?.size()).map_err(io::Error::other)?;
            SourceFile { stat: Stat { path: utf8(path)?, mode, size, ..Stat::default() }, content }
        }
    })
}

fn directory(path: &BString) -> Result<Stat, SourceError> {
    const DIRECTORY: u32 = 1 << 31;
    Ok(Stat { path: utf8(path)?, mode: DIRECTORY | 0o755, ..Stat::default() })
}

fn utf8(bytes: &[u8]) -> Result<String, SourceError> { bytes.to_str().map(str::to_owned).map_err(|_| SourceError::NonUtf8 { path: PathBuf::from(bytes.to_str_lossy().into_owned()) }) }
