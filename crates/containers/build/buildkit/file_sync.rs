use core::num::NonZero;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{io, thread};

use bollard_buildkit_proto::fsutil::types::packet::PacketType;
use bollard_buildkit_proto::fsutil::types::{Packet, Stat};
use bollard_buildkit_proto::moby::filesync::v1::file_sync_server::FileSync;
use futures::{Stream, StreamExt, TryStreamExt, stream};
use gix::bstr::ByteSlice;
use gix::object::tree::EntryKind;
use gix::traverse::tree::recorder::Entry;
use gix::{ObjectId, Repository, ThreadSafeRepository};
use nonempty_collections::NEVec;
use tar::{EntryType, Header};
use tokio::sync::Semaphore;
use tokio::task;
use tokio_util::task::AbortOnDropHandle;
use tonic::{Response, Status, Streaming};
use zirbana_registry::layout::Layer;

use crate::definition::CONTEXT;
use crate::source::{Refusal, Snapshot, SourceError, blocking, entries};

// --- [VALUES] --------------------------------------------------------------------------

const IN_FLIGHT_BYTES: u32 = 16 * 1024 * 1024;
const CHUNK: usize = 32 * 1024;

// --- [TYPES] ---------------------------------------------------------------------------

struct SourceFile {
    stat: Stat,
    content: Option<ObjectId>,
}

#[derive(Clone)]
pub(crate) struct FileTree {
    repository: ThreadSafeRepository,
    files: Arc<[SourceFile]>,
}

impl FileTree {
    pub(crate) async fn read(snapshot: &Snapshot) -> Result<Self, SourceError> {
        let snapshot = snapshot.clone();
        blocking(move || {
            let git = gix::open(snapshot.repository())?;
            let mut files = entries(&git, snapshot.tree())?.into_iter().map(|entry| file(&git, entry)).collect::<Result<Vec<_>, _>>()?;
            files.sort_unstable_by(|left, right| Path::new(&left.stat.path).cmp(Path::new(&right.stat.path)));
            Ok(Self { repository: git.into_sync(), files: files.into() })
        })
        .await
    }

    pub(crate) fn append(&self, layer: &mut Layer<'_>, folder: &Path) -> io::Result<()> {
        let git = self.repository.to_thread_local();
        self.files.iter().try_for_each(|SourceFile { stat, content }| {
            let (path, mut header) = (folder.join(&stat.path), Header::new_gnu());
            header.set_mode(stat.mode & 0o777);
            match content {
                Some(object) => {
                    let blob = git.find_blob(*object).map_err(io::Error::other)?.take_data();
                    header.set_size(u64::try_from(blob.len()).map_err(io::Error::other)?);
                    layer.append_data(&mut header, path, blob.as_slice())
                }
                None if stat.linkname.is_empty() => Ok(()),
                None => {
                    header.set_entry_type(EntryType::Symlink);
                    header.set_size(0);
                    layer.append_link(&mut header, path, &stat.linkname)
                }
            }
        })
    }

    fn lookup(&self, id: u32) -> Result<(ObjectId, u32), Status> {
        let file = usize::try_from(id).ok().and_then(|index| self.files.get(index));
        let (object, size) = file.and_then(|file| Some((file.content?, file.stat.size))).ok_or_else(|| Status::invalid_argument(format!("no source file with ID {id}")))?;
        Ok((object, u32::try_from(size.max(0)).unwrap_or(u32::MAX).clamp(1, IN_FLIGHT_BYTES)))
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
                    let (object, cost) = tree.lookup(id)?;
                    let permit = Arc::clone(&budget).acquire_many_owned(cost).await.map_err(|error| Status::internal(error.to_string()))?;
                    let source = tree.repository.clone();
                    let read = async move {
                        let reading = task::spawn_blocking(move || source.to_thread_local().find_blob(object).map(|mut blob| blob.take_data()).map_err(|error| Status::data_loss(error.to_string())));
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

fn file(git: &Repository, Entry { mode, filepath, oid }: Entry) -> Result<SourceFile, SourceError> {
    const DIRECTORY: u32 = 1 << 31;
    const SYMLINK: u32 = 1 << 27;
    let path = utf8(&filepath)?;
    Ok(match mode.kind() {
        EntryKind::Commit => return Err(SourceError::Refused { paths: NEVec::new((filepath, Refusal::Uninitialized)) }),
        EntryKind::Tree => SourceFile { stat: Stat { path, mode: DIRECTORY | 0o755, ..Stat::default() }, content: None },
        EntryKind::Link => SourceFile { stat: Stat { path, mode: SYMLINK | 0o777, linkname: utf8(&git.find_blob(oid)?.data)?, ..Stat::default() }, content: None },
        kind @ (EntryKind::Blob | EntryKind::BlobExecutable) => {
            let permissions = if kind == EntryKind::BlobExecutable { 0o755 } else { 0o644 };
            let size = i64::try_from(git.find_header(oid)?.size()).map_err(io::Error::other)?;
            SourceFile { stat: Stat { path, mode: permissions, size, ..Stat::default() }, content: Some(oid) }
        }
    })
}

fn utf8(bytes: &[u8]) -> Result<String, SourceError> { bytes.to_str().map(str::to_owned).map_err(|_| SourceError::NonUtf8 { path: PathBuf::from(bytes.to_str_lossy().into_owned()) }) }
