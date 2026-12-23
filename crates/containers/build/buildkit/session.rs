use core::pin::pin;
use std::collections::HashMap;
use std::io;

use bollard_buildkit_proto::health::health_check_response::ServingStatus;
use bollard_buildkit_proto::health::health_server::{Health, HealthServer};
use bollard_buildkit_proto::health::{HealthCheckRequest, HealthCheckResponse, HealthListRequest, HealthListResponse};
use bollard_buildkit_proto::moby::buildkit::v1::BytesMessage;
use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::filesync::v1::file_sync_server::FileSyncServer;
use bytes::Bytes;
use futures::channel::mpsc;
use futures::{SinkExt, TryStreamExt, future, stream};
use hyper::Request;
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio_util::io::{CopyToBytes, SinkWriter, StreamReader};
use tonic::metadata::MetadataValue;
use tonic::{Response, Status};
use tower_service::Service;

use super::Connection;
use crate::buildkit::file_sync::FileTree;
use crate::errors::BuildError;

// --- [TYPES] ---------------------------------------------------------------------------

struct SessionHealth;

#[tonic::async_trait]
impl Health for SessionHealth {
    type WatchStream = stream::Empty<Result<HealthCheckResponse, Status>>;

    async fn check(&self, _: tonic::Request<HealthCheckRequest>) -> Result<Response<HealthCheckResponse>, Status> { Ok(Response::new(HealthCheckResponse { status: ServingStatus::Serving.into() })) }

    async fn list(&self, _: tonic::Request<HealthListRequest>) -> Result<Response<HealthListResponse>, Status> {
        Ok(Response::new(HealthListResponse { statuses: HashMap::from([(String::new(), HealthCheckResponse { status: ServingStatus::Serving.into() })]) }))
    }

    async fn watch(&self, _: tonic::Request<HealthCheckRequest>) -> Result<Response<Self::WatchStream>, Status> { Err(Status::unimplemented("the session answers unary health requests")) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn serve<T>(mut client: ControlClient<Connection>, id: &str, files: FileTree, solve: impl Future<Output = Result<T, BuildError>>) -> Result<T, BuildError> {
    const METHODS: [&str; 2] = ["/moby.filesync.v1.FileSync/DiffCopy", "/grpc.health.v1.Health/Check"];
    let (sender, outgoing) = mpsc::channel(1);
    let mut request = tonic::Request::new(outgoing);
    let metadata = request.metadata_mut();
    metadata.insert("x-docker-expose-session-uuid", id.parse().map_err(io::Error::other)?);
    for method in METHODS {
        metadata.append("x-docker-expose-session-grpc-method", MetadataValue::from_static(method));
    }
    let failed = |source: Status| BuildError::Solve { name: id.to_owned(), output: "".into(), source: Box::new(source) };
    let incoming = client.session(request).await.map_err(failed)?.into_inner();
    let reader = StreamReader::new(incoming.map_ok(|message: BytesMessage| Bytes::from(message.data)).map_err(io::Error::other));
    let sink = sender.sink_map_err(io::Error::other).with(|bytes: Bytes| core::future::ready(Ok::<_, io::Error>(BytesMessage { data: bytes.into() })));
    let writer = SinkWriter::new(CopyToBytes::new(sink));
    let (files, health) = (FileSyncServer::new(files), HealthServer::new(SessionHealth));
    let service = service_fn(move |message: Request<hyper::body::Incoming>| {
        let (mut files, mut health) = (files.clone(), health.clone());
        async move { if message.uri().path().starts_with("/grpc.health.v1.Health/") { health.call(message).await } else { files.call(message).await } }
    });
    let session = http2::Builder::new(TokioExecutor::new()).serve_connection(TokioIo::new(tokio::io::join(reader, writer)), service);
    match future::select(pin!(solve), pin!(session)).await {
        future::Either::Left((result, _)) => result,
        future::Either::Right((ended, solving)) => {
            if let Err(error) = ended {
                tracing::warn!(session = id, %error, "BuildKit session ended before its build");
            }
            solving.await
        }
    }
}
