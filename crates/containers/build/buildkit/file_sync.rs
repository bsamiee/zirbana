use core::iter;
use core::num::NonZero;
use std::error::Report;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{io, thread};

use bollard_buildkit_proto::fsutil::types::packet::PacketType;
use bollard_buildkit_proto::fsutil::types::{Packet, Stat};
use bollard_buildkit_proto::moby::filesync::v1::file_sync_server::FileSync;
use bytes::Bytes;
use futures::{Stream, StreamExt, TryStreamExt, stream};
use gix::bstr::ByteSlice;
use gix::object::tree::EntryKind;
use gix::traverse::tree::recorder::Entry;
use gix::{ObjectId, Repository, ThreadSafeRepository};
use tokio::sync::Semaphore;
use tokio::task;
use tokio_util::task::AbortOnDropHandle;
use tonic::{Response, Status, Streaming};

use crate::definition::CONTEXT;
use crate::source::{Snapshot, SourceError, entries, permissions};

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
        let listing = snapshot.open(|git, tree| {
            let mut files = entries(&git, tree)?.into_iter().map(|entry| file(&git, entry)).collect::<Result<Vec<_>, _>>()?;
            files.sort_unstable_by(|left, right| Path::new(&left.stat.path).cmp(Path::new(&right.stat.path)));
            Ok(Self { repository: git.into_sync(), files: files.into() })
        });
        listing.await
    }

    fn requested(&self, id: u32) -> Result<(&Stat, ObjectId), Status> {
        let file = usize::try_from(id).ok().and_then(|index| self.files.get(index));
        file.and_then(|file| Some((&file.stat, file.content?))).ok_or_else(|| Status::invalid_argument(format!("no source file with ID {id}")))
    }
}

#[tonic::async_trait]
impl FileSync for FileTree {
    type DiffCopyStream = impl Stream<Item = Result<Packet, Status>> + Send;
    type TarStreamStream = stream::Empty<Result<Packet, Status>>;

    async fn diff_copy(&self, request: tonic::Request<Streaming<Packet>>) -> Result<Response<Self::DiffCopyStream>, Status> {
        const IN_FLIGHT_BYTES: u32 = 16 * 1024 * 1024;
        const CHUNK: usize = 32 * 1024;
        let name = request.metadata().get("dir-name").and_then(|value| value.to_str().ok());
        (name == Some(CONTEXT)).ok_or_else(|| Status::not_found("no such source directory"))?;
        let listing = Arc::clone(&self.files);
        let stats = (0_usize..).map_while(move |index| listing.get(index).map(|file| Packet { stat: Some(file.stat.clone()), ..Packet::default() })).chain([Packet::default()]);
        let parallelism = thread::available_parallelism().map_or(1, NonZero::get);
        let semaphore = Arc::new(Semaphore::new(usize::try_from(IN_FLIGHT_BYTES).unwrap_or(usize::MAX)));
        let requests = stream::try_unfold((self.clone(), request.into_inner(), semaphore), async |(tree, mut incoming, budget)| {
            let packet = incoming.message().await?.ok_or_else(|| Status::cancelled("source receiver disconnected"))?;
            match PacketType::try_from(packet.r#type) {
                Ok(PacketType::PacketReq) => {
                    let id = packet.id;
                    let (stat, object) = tree.requested(id)?;
                    let (path, cost) = (stat.path.clone(), u32::try_from(stat.size).map_or(IN_FLIGHT_BYTES, |size| size.min(IN_FLIGHT_BYTES)));
                    let permit = Arc::clone(&budget).acquire_many_owned(cost).await.map_err(|error| Status::internal(error.to_string()))?;
                    let source = tree.repository.clone();
                    let read = async move {
                        let reading = task::spawn_blocking(move || {
                            let blob = source.to_thread_local().find_blob(object).map(|mut blob| blob.take_data());
                            blob.map(Bytes::from).map_err(|error| Status::data_loss(format!("could not read `{path}`: {}", Report::new(error))))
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
        let payloads = requests.try_buffer_unordered(parallelism).map_ok(|(id, mut bytes, permit)| {
            let packet = move |data| Ok(Packet { r#type: PacketType::PacketData.into(), id, data, ..Packet::default() });
            let chunks = iter::from_fn(move || (!bytes.is_empty()).then(|| packet(bytes.split_to(bytes.len().min(CHUNK)).into())));
            stream::iter(chunks).chain(stream::once(async move {
                drop(permit);
                packet(Vec::new())
            }))
        });
        let finish = stream::once(core::future::ready(Ok(Packet { r#type: PacketType::PacketFin.into(), ..Packet::default() })));
        Ok(Response::new(stream::select(stream::iter(stats.map(Ok)), payloads.try_flatten().chain(finish))))
    }

    async fn tar_stream(&self, _: tonic::Request<Streaming<Packet>>) -> Result<Response<Self::TarStreamStream>, Status> { Err(Status::unimplemented("this session serves FileSync DiffCopy")) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn file(git: &Repository, Entry { mode, filepath, oid }: Entry) -> Result<SourceFile, SourceError> {
    const DIRECTORY: u32 = 1 << 31;
    const SYMLINK: u32 = 1 << 27;
    let stat = Stat { path: utf8(&filepath)?, mod_time: modified(oid), ..Stat::default() };
    let size = || Ok::<_, SourceError>(i64::try_from(git.find_header(oid)?.size()).map_err(io::Error::other)?);
    Ok(match mode.kind() {
        EntryKind::Tree | EntryKind::Commit => SourceFile { stat: Stat { mode: DIRECTORY | 0o755, ..stat }, content: None },
        EntryKind::Link => SourceFile { stat: Stat { mode: SYMLINK | 0o777, size: size()?, linkname: utf8(&git.find_blob(oid)?.data)?, ..stat }, content: None },
        kind @ (EntryKind::Blob | EntryKind::BlobExecutable) => SourceFile { stat: Stat { mode: permissions(kind), size: size()?, ..stat }, content: Some(oid) },
    })
}

fn modified(object: ObjectId) -> i64 {
    const APRIL_1988: i64 = 1 << 59;
    object.as_slice().iter().take(7).fold(0, |time, &byte| (time << 8) | i64::from(byte)) | APRIL_1988
}

fn utf8(bytes: &[u8]) -> Result<String, SourceError> { bytes.to_str().map(str::to_owned).map_err(|_| SourceError::NonUtf8 { path: PathBuf::from(bytes.to_str_lossy().into_owned()) }) }
