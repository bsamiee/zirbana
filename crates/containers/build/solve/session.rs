use core::ops::ControlFlow;
use core::pin::pin;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bollard_buildkit_proto::fsutil::types::packet::PacketType;
use bollard_buildkit_proto::fsutil::types::{Packet, Stat};
use bollard_buildkit_proto::health::health_check_response::ServingStatus;
use bollard_buildkit_proto::health::health_server::{Health, HealthServer};
use bollard_buildkit_proto::health::{HealthCheckRequest, HealthCheckResponse, HealthListRequest, HealthListResponse};
use bollard_buildkit_proto::moby::filesync::v1::file_sync_server::{FileSync, FileSyncServer};
use futures::{Stream, StreamExt, TryStreamExt, future, stream};
use gix::ObjectId;
use gix::bstr::{BStr, ByteSlice};
use gix::object::tree::EntryKind;
use gix::objs::tree::EntryRef;
use gix::traverse::tree::Recorder;
use hyper::client::conn::http1;
use hyper::header::{CONNECTION, HOST, UPGRADE};
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tempfile::TempDir;
use tonic::body::Body;
use tonic::{Response, Status, Streaming};
use tower_service::Service;
use zirbana_docker::endpoint::{Docker, HOST_NAME, opened};

use crate::errors::ImageError;
use crate::recipe::BUILD_INPUT;
use crate::snapshot::{Snapshot, TreeEntries};

#[derive(Clone)]
pub(super) struct Context {
    files: Arc<[(Stat, Option<ObjectId>)]>,
    repository: PathBuf,
    storage: Option<Arc<TempDir>>,
}

impl Context {
    pub(super) async fn capture(snapshot: &Snapshot) -> Result<Option<Self>, ImageError> {
        let Snapshot { repository, storage, tree, prefix, .. } = snapshot;
        let (repository, storage, tree, prefix) = (repository.clone(), storage.clone(), *tree, prefix.clone());
        tokio::task::spawn_blocking(move || {
            let git = gix::open(&repository)?;
            let root = git.find_tree(tree)?;
            let selected = if prefix.as_os_str().is_empty() { root } else { root.lookup_entry_by_path(&prefix)?.ok_or(ImageError::MissingInput { path: prefix })?.object()?.try_into_tree()? };
            let mut files = Vec::new();
            let mut stopped = None;
            let observe = |path: &BStr, entry: &EntryRef<'_>| {
                let stat = (|| -> Result<_, ImageError> {
                    const DIRECTORY: u32 = 1 << 31;
                    const SYMLINK: u32 = 1 << 27;
                    let Some(path) = Path::new(OsStr::from_bytes(path)).to_str() else { return Ok(None) };
                    let object = entry.oid.to_owned();
                    let (mode, size, linkname, file) = match entry.mode.kind() {
                        EntryKind::Tree => (DIRECTORY | 0o755, 0, String::new(), None),
                        EntryKind::Blob | EntryKind::BlobExecutable => {
                            let mode = match entry.mode.kind() {
                                EntryKind::BlobExecutable => 0o755,
                                _ => 0o644,
                            };
                            (mode, i64::try_from(git.find_header(object)?.size()).map_err(io::Error::other)?, String::new(), Some(object))
                        }
                        EntryKind::Link => {
                            let target = git.find_blob(object)?;
                            let Ok(link) = target.data.to_str() else { return Ok(None) };
                            (SYMLINK | 0o777, 0, link.to_owned(), None)
                        }
                        EntryKind::Commit => return Ok(None),
                    };
                    Ok(Some((Stat { path: path.to_owned(), mode, size, linkname, ..Stat::default() }, file)))
                })();
                match stat {
                    Ok(Some(stat)) => {
                        files.push(stat);
                        ControlFlow::Continue(true)
                    }
                    stop => {
                        stopped = Some(stop.map(drop));
                        ControlFlow::Break(())
                    }
                }
            };
            selected.traverse().depthfirst(&mut TreeEntries { paths: Recorder::default(), observe })?;
            match stopped.transpose()? {
                Some(()) => Ok(None),
                None => {
                    files.sort_unstable_by(|(left, _), (right, _)| Path::new(&left.path).cmp(Path::new(&right.path)));
                    Ok(Some(Self { files: files.into(), repository, storage }))
                }
            }
        })
        .await
        .map_err(io::Error::other)?
    }

    async fn open_blob(&self, id: u32) -> Result<Vec<u8>, Status> {
        let object =
            usize::try_from(id).ok().and_then(|index| self.files.get(index)).and_then(|(_, object)| *object).ok_or_else(|| Status::invalid_argument(format!("no source file with ID {id}")))?;
        let (storage, repository) = (self.storage.clone(), self.repository.clone());
        tokio::task::spawn_blocking(move || -> Result<_, gix::Error> {
            let git = gix::open(repository)?;
            let bytes = git.find_blob(object)?.take_data();
            drop(git);
            drop(storage);
            Ok(bytes)
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))?
        .map_err(|error| Status::data_loss(error.to_string()))
    }
}

#[tonic::async_trait]
impl FileSync for Context {
    type DiffCopyStream = impl Stream<Item = Result<Packet, Status>> + Send;
    type TarStreamStream = stream::Empty<Result<Packet, Status>>;

    async fn diff_copy(&self, request: tonic::Request<Streaming<Packet>>) -> Result<Response<Self::DiffCopyStream>, Status> {
        let name = request.metadata().get("dir-name").and_then(|value| value.to_str().ok());
        (name == Some(BUILD_INPUT)).ok_or_else(|| Status::not_found("no such source directory"))?;
        let listing = self.files.clone();
        let directory = self.clone();
        let stats = stream::unfold((listing, 0), async |(files, index)| {
            let (stat, _) = files.get(index)?;
            Some((Packet { stat: Some(stat.clone()), ..Packet::default() }, (files, index + 1)))
        })
        .chain(stream::once(core::future::ready(Packet::default())))
        .map(Ok);
        let packets = stream::try_unfold(Some((directory, request.into_inner())), async |state| {
            let Some((context, mut incoming)) = state else { return Ok(None) };
            let packet = incoming.message().await?.ok_or_else(|| Status::cancelled("source receiver disconnected"))?;
            match PacketType::try_from(packet.r#type) {
                Ok(PacketType::PacketReq) => {
                    let id = packet.id;
                    let bytes = context.open_blob(id).await?;
                    Ok(Some(((id, bytes, PacketType::PacketData), Some((context, incoming)))))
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

struct SessionHealth;

#[tonic::async_trait]
impl Health for SessionHealth {
    type WatchStream = stream::Empty<Result<HealthCheckResponse, Status>>;

    async fn check(&self, request: tonic::Request<HealthCheckRequest>) -> Result<Response<HealthCheckResponse>, Status> {
        match request.get_ref().service.as_str() {
            "" | "moby.filesync.v1.FileSync" => Ok(Response::new(HealthCheckResponse { status: ServingStatus::Serving.into() })),
            _ => Err(Status::not_found("unknown BuildKit session service")),
        }
    }

    async fn list(&self, _: tonic::Request<HealthListRequest>) -> Result<Response<HealthListResponse>, Status> {
        Ok(Response::new(HealthListResponse { statuses: HashMap::from([(String::new(), HealthCheckResponse { status: ServingStatus::Serving.into() })]) }))
    }

    async fn watch(&self, _: tonic::Request<HealthCheckRequest>) -> Result<Response<Self::WatchStream>, Status> { Err(Status::unimplemented("the session uses unary health requests")) }
}

pub(super) async fn serve<T>(docker: &Docker, id: &str, context: Context, solve: impl Future<Output = Result<T, ImageError>>) -> Result<T, ImageError> {
    let request = Request::builder()
        .method(Method::POST)
        .uri("/session")
        .header(HOST, HOST_NAME)
        .header(CONNECTION, "Upgrade")
        .header(UPGRADE, "h2c")
        .header("X-Docker-Expose-Session-Uuid", id)
        .header("X-Docker-Expose-Session-Grpc-Method", "/moby.filesync.v1.FileSync/DiffCopy")
        .header("X-Docker-Expose-Session-Grpc-Method", "/grpc.health.v1.Health/Check")
        .body(Body::empty())
        .map_err(io::Error::other)?;
    let socket = opened(docker.reach()).await?;
    let (mut sender, driver) = http1::handshake(TokioIo::new(socket)).await.map_err(io::Error::other)?;
    let upgrade = async {
        let response = sender.send_request(request).await.map_err(io::Error::other)?;
        (response.status() == StatusCode::SWITCHING_PROTOCOLS).ok_or_else(|| io::Error::other(format!("Docker's BuildKit session returned {}", response.status())))?;
        hyper::upgrade::on(response).await.map_err(io::Error::other)
    };
    let upgraded = match future::select(pin!(upgrade), pin!(driver.with_upgrades())).await {
        future::Either::Left((upgraded, _)) => upgraded,
        future::Either::Right((finished, upgraded)) => {
            finished.map_err(io::Error::other)?;
            upgraded.await
        }
    }?;
    let files = FileSyncServer::new(context);
    let health = HealthServer::new(SessionHealth);
    let service = service_fn(move |message: Request<hyper::body::Incoming>| {
        let (mut files, mut health) = (files.clone(), health.clone());
        async move { if message.uri().path().starts_with("/grpc.health.v1.Health/") { health.call(message).await } else { files.call(message).await } }
    });
    let session = http2::Builder::new(TokioExecutor::new()).serve_connection(upgraded, service);
    match future::select(pin!(solve), pin!(session)).await {
        future::Either::Left((result, _)) => result,
        future::Either::Right((ended, solving)) => {
            if let Err(error) = ended {
                tracing::warn!(session = id, %error, "BuildKit session ended before solve completed");
            }
            solving.await
        }
    }
}
