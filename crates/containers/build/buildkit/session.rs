use core::{future::ready, iter};
use std::collections::BTreeMap;
use std::error::Report;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bollard_buildkit_proto::fsutil::types::packet::PacketType;
use bollard_buildkit_proto::fsutil::types::{Packet, Stat};
use bollard_buildkit_proto::moby::buildkit::secrets::v1::secrets_server::{self, SecretsServer};
use bollard_buildkit_proto::moby::buildkit::secrets::v1::{GetSecretRequest, GetSecretResponse};
use bollard_buildkit_proto::moby::filesync::v1::auth_server::{self, Auth, AuthServer};
use bollard_buildkit_proto::moby::filesync::v1::file_send_server::{self, FileSend, FileSendServer};
use bollard_buildkit_proto::moby::filesync::v1::file_sync_server::{self, FileSync, FileSyncServer};
use bollard_buildkit_proto::moby::filesync::v1::{
    CredentialsRequest, CredentialsResponse, FetchTokenRequest, FetchTokenResponse, GetTokenAuthorityRequest, GetTokenAuthorityResponse, VerifyTokenAuthorityRequest, VerifyTokenAuthorityResponse,
};
use bollard_buildkit_proto::{moby::buildkit::v1::BytesMessage, moby::buildkit::v1::control_client::ControlClient, moby::filesync};
use bytes::Bytes;
use futures::{SinkExt, Stream, StreamExt, TryFutureExt, TryStreamExt, channel::mpsc, stream};
use gix::{ObjectId, Repository, bstr::ByteSlice, object::tree::EntryKind, traverse::tree::recorder::Entry};
use hyper::server::conn::http2;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::service::TowerToHyperService;
use itertools::Itertools;
use secrecy::ExposeSecret;
use tokio::io::{AsyncWrite, AsyncWriteExt, copy_buf};
use tokio::sync::Mutex;
use tokio_util::io::{CopyToBytes, SinkWriter, StreamReader};
use tonic::metadata::{Ascii, MetadataValue};
use tonic::{Request, Response, Status, Streaming, service::Routes, transport::Channel};
use zirbana_registry::{Credential, Credentials, Host, credentials::InvalidHost};

use crate::secrets::Secrets;
use crate::source::{Snapshot, SourceError, entries, permissions};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) type Archive = Box<dyn AsyncWrite + Send + Unpin>;

#[derive(Clone)]
pub(super) struct FileTree {
    source: Snapshot,
    files: Arc<[(Stat, ObjectId)]>,
}

impl FileTree {
    pub(super) async fn read(source: Snapshot) -> Result<Self, SourceError> {
        let listing = source.open(|git, tree| {
            let files = entries(&git, tree)?.into_iter().map(|entry| Ok((stat(&git, &entry)?, entry.oid))).collect::<Result<Vec<_>, SourceError>>()?;
            Ok(files.into_iter().sorted_unstable_by(|(left, _), (right, _)| Path::new(&left.path).cmp(Path::new(&right.path))).collect())
        });
        let files = listing.await?;
        Ok(Self { source, files })
    }

    async fn content(self, id: u32) -> Result<Bytes, Status> {
        let object = usize::try_from(id).ok().and_then(|index| self.files.get(index)).map(|(_, object)| *object).ok_or_else(|| Status::invalid_argument(format!("no source file with ID {id}")))?;
        self.source.open(move |git, _| Ok(git.find_blob(object)?.take_data().into())).await.map_err(|error| Status::data_loss(error.to_string()))
    }
}

pub(super) struct Session {
    pub(super) credentials: Arc<dyn Credentials>,
    pub(super) folders: Arc<BTreeMap<String, FileTree>>,
    pub(super) secrets: Secrets,
    pub(super) shared_key: String,
    pub(super) archive: Mutex<Option<Archive>>,
}

impl Session {
    pub(super) async fn serve(self, id: &str, mut client: ControlClient<Channel>) -> Result<impl Future<Output = Status> + use<>, Status> {
        const WINDOW: u32 = i32::MAX.cast_unsigned();
        let (sender, outgoing) = mpsc::channel(1);
        let mut request = Request::new(outgoing);
        let methods =
            [(file_sync_server::SERVICE_NAME, "DiffCopy"), (file_send_server::SERVICE_NAME, "DiffCopy"), (auth_server::SERVICE_NAME, "Credentials"), (secrets_server::SERVICE_NAME, "GetSecret")];
        let exposed = methods.map(|(service, method)| ("x-docker-expose-session-grpc-method", format!("/{service}/{method}")));
        for (key, value) in [("x-docker-expose-session-uuid", id.to_owned()), ("x-docker-expose-session-sharedkey", self.shared_key.clone())].into_iter().chain(exposed) {
            request.metadata_mut().append(key, value.parse::<MetadataValue<Ascii>>().map_err(|error| Status::invalid_argument(error.to_string()))?);
        }
        let incoming = client.session(request).await?.into_inner();
        let reader = StreamReader::new(incoming.map_ok(|message: BytesMessage| Bytes::from(message.data)).map_err(io::Error::other));
        let sink = sender.sink_map_err(io::Error::other).with(|bytes: Bytes| ready(Ok::<_, io::Error>(BytesMessage { data: bytes.into() })));
        let writer = SinkWriter::new(CopyToBytes::new(sink));
        let (_, health) = tonic_health::server::health_reporter();
        let session = Arc::new(self);
        let routes = Routes::new(health).add_service(FileSyncServer::from_arc(Arc::clone(&session))).add_service(FileSendServer::from_arc(Arc::clone(&session)));
        let routes = routes.add_service(AuthServer::from_arc(Arc::clone(&session))).add_service(SecretsServer::from_arc(session));
        let mut http = http2::Builder::new(TokioExecutor::new());
        http.initial_connection_window_size(WINDOW);
        let connection = http.serve_connection(TokioIo::new(tokio::io::join(reader, writer)), TowerToHyperService::new(routes));
        Ok(connection.map_ok_or_else(|error| Status::from_error(Box::new(error)), |()| Status::unavailable("BuildKit closed the build session")))
    }
}

#[tonic::async_trait]
impl Auth for Session {
    async fn credentials(&self, request: Request<CredentialsRequest>) -> Result<Response<CredentialsResponse>, Status> {
        let host = request.into_inner().host.parse::<Host>().map_err(|error: InvalidHost| Status::invalid_argument(error.to_string()))?;
        let login = self.credentials.find(&host).await.map_err(|error| Status::internal(Report::new(error).to_string()))?;
        let (username, secret) = login.map_or_default(|credential| match credential {
            Credential::Password(user, password) => (user, password),
            Credential::Identity(token) => (String::new(), token),
        });
        Ok(Response::new(CredentialsResponse { username, secret: secret.expose_secret().to_owned() }))
    }

    async fn fetch_token(&self, _: Request<FetchTokenRequest>) -> Result<Response<FetchTokenResponse>, Status> { Err(unsupported_token_rpc()) }
    async fn get_token_authority(&self, _: Request<GetTokenAuthorityRequest>) -> Result<Response<GetTokenAuthorityResponse>, Status> { Err(unsupported_token_rpc()) }
    async fn verify_token_authority(&self, _: Request<VerifyTokenAuthorityRequest>) -> Result<Response<VerifyTokenAuthorityResponse>, Status> { Err(unsupported_token_rpc()) }
}

#[tonic::async_trait]
impl secrets_server::Secrets for Session {
    async fn get_secret(&self, request: Request<GetSecretRequest>) -> Result<Response<GetSecretResponse>, Status> {
        let id = request.into_inner().id;
        let value = self.secrets.get(&id).ok_or_else(|| Status::not_found(format!("secret {id}")))?;
        Ok(Response::new(GetSecretResponse { data: value.expose_secret().to_vec() }))
    }
}

#[tonic::async_trait]
impl FileSync for Session {
    type DiffCopyStream = impl Stream<Item = Result<Packet, Status>> + Send;
    type TarStreamStream = stream::Empty<Result<Packet, Status>>;

    async fn diff_copy(&self, request: Request<Streaming<Packet>>) -> Result<Response<Self::DiffCopyStream>, Status> {
        const CHUNK: usize = 32 * 1024;
        const READS: usize = 4;
        let name = request.metadata().get("dir-name").and_then(|name| name.to_str().ok()).unwrap_or_default();
        let tree = self.folders.get(name).cloned().ok_or_else(|| Status::not_found(format!("this session has no folder `{name}`")))?;
        let listing = Arc::clone(&tree.files);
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

#[tonic::async_trait]
impl FileSend for Session {
    type DiffCopyStream = stream::Empty<Result<filesync::v1::BytesMessage, Status>>;

    async fn diff_copy(&self, request: Request<Streaming<filesync::v1::BytesMessage>>) -> Result<Response<Self::DiffCopyStream>, Status> {
        let mut archive = self.archive.lock().await.take().ok_or_else(|| Status::failed_precondition("this session waits for no archive"))?;
        let mut content = StreamReader::new(request.into_inner().map_ok(|message| Bytes::from(message.data)).map_err(io::Error::other));
        copy_buf(&mut content, &mut archive).await?;
        archive.shutdown().await?;
        Ok(Response::new(stream::empty()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unsupported_token_rpc() -> Status { Status::unimplemented("BuildKit fetches registry tokens itself") }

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
