use core::{future::ready, iter};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bollard_buildkit_proto::fsutil::types::packet::PacketType;
use bollard_buildkit_proto::fsutil::types::{Packet, Stat};
use bollard_buildkit_proto::moby::filesync::v1::file_sync_server::FileSync;
use bytes::Bytes;
use futures::{Stream, StreamExt, TryFutureExt, TryStreamExt, stream};
use gix::{ObjectId, Repository, ThreadSafeRepository, bstr::ByteSlice, object::tree::EntryKind, traverse::tree::recorder::Entry};
use tokio::task;
use tonic::{Request, Response, Status, Streaming};

use crate::image::dockerfile::BUILD_CONTEXT;
use crate::source::{Snapshot, SourceError, entries, permissions};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) struct FileTree {
    repository: ThreadSafeRepository,
    files: Arc<[(Stat, ObjectId)]>,
}

impl FileTree {
    pub(crate) async fn from_snapshot(snapshot: &Snapshot) -> Result<Self, SourceError> {
        snapshot
            .open(|git, tree| {
                let mut files = entries(&git, tree)?.into_iter().map(|entry| Ok((stat(&git, &entry)?, entry.oid))).collect::<Result<Vec<_>, SourceError>>()?;
                files.sort_unstable_by(|(left, _), (right, _)| Path::new(&left.path).cmp(Path::new(&right.path)));
                Ok(Self { repository: git.into_sync(), files: files.into() })
            })
            .await
    }

    async fn content(self, id: u32) -> Result<Bytes, Status> {
        let object = usize::try_from(id).ok().and_then(|index| self.files.get(index)).map(|(_, object)| *object).ok_or_else(|| Status::invalid_argument(format!("no source file with ID {id}")))?;
        let reading = task::spawn_blocking(move || self.repository.to_thread_local().find_blob(object).map(|mut blob| blob.take_data()).map_err(|error| Status::data_loss(error.to_string())));
        Ok(reading.await.map_err(|error| Status::internal(error.to_string()))??.into())
    }
}

#[tonic::async_trait]
impl FileSync for FileTree {
    type DiffCopyStream = impl Stream<Item = Result<Packet, Status>> + Send;
    type TarStreamStream = stream::Empty<Result<Packet, Status>>;

    async fn diff_copy(&self, request: Request<Streaming<Packet>>) -> Result<Response<Self::DiffCopyStream>, Status> {
        const CHUNK: usize = 32 * 1024;
        const READS: usize = 4;
        let name = request.metadata().get("dir-name").and_then(|name| name.to_str().ok());
        let listing = if name == Some(BUILD_CONTEXT) { Arc::clone(&self.files) } else { Arc::default() };
        let tree = self.clone();
        let stats = (0_usize..).map_while(move |index| listing.get(index).map(|(stat, _)| Packet { stat: Some(stat.clone()), ..Packet::default() })).chain([Packet::default()]);
        let requested = request.into_inner().try_take_while(|packet| ready(Ok(packet.r#type == i32::from(PacketType::PacketReq))));
        let contents = requested.map_ok(move |Packet { id, .. }| tree.clone().content(id).map_ok(move |bytes| (id, bytes))).try_buffer_unordered(READS);
        let payloads = contents.map_ok(|(id, mut bytes)| {
            let packet = move |data| Ok(Packet { r#type: PacketType::PacketData.into(), id, data, ..Packet::default() });
            let chunks = iter::from_fn(move || (!bytes.is_empty()).then(|| packet(bytes.split_to(bytes.len().min(CHUNK)).into())));
            stream::iter(chunks.chain([packet(Vec::new())]))
        });
        let finish = stream::once(ready(Ok(Packet { r#type: PacketType::PacketFin.into(), ..Packet::default() })));
        Ok(Response::new(stream::select(stream::iter(stats.map(Ok)), payloads.try_flatten().chain(finish))))
    }

    async fn tar_stream(&self, _: Request<Streaming<Packet>>) -> Result<Response<Self::TarStreamStream>, Status> { Err(Status::unimplemented("this session serves FileSync DiffCopy")) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn stat(git: &Repository, Entry { mode, filepath, oid }: &Entry) -> Result<Stat, SourceError> {
    const DIRECTORY: u32 = 1 << 31;
    const SYMLINK: u32 = 1 << 27;
    const MTIME_EPOCH: i64 = 1 << 59;
    let content = oid.as_slice().first_chunk().map_or(0, |bytes| u64::from_be_bytes(*bytes) >> 8);
    let stat = Stat { path: utf8(filepath)?, mod_time: content.cast_signed() | MTIME_EPOCH, ..Stat::default() };
    Ok(match mode.kind() {
        EntryKind::Tree | EntryKind::Commit => Stat { mode: DIRECTORY | 0o755, ..stat },
        EntryKind::Link => Stat { mode: SYMLINK | 0o777, linkname: utf8(&git.find_blob(*oid)?.data)?, ..stat },
        kind @ (EntryKind::Blob | EntryKind::BlobExecutable) => Stat { mode: permissions(kind), size: i64::try_from(git.find_header(*oid)?.size()).map_err(io::Error::other)?, ..stat },
    })
}

fn utf8(bytes: &[u8]) -> Result<String, SourceError> { bytes.to_str().map(str::to_owned).map_err(|_| SourceError::NonUtf8 { path: PathBuf::from(bytes.to_str_lossy().into_owned()) }) }
