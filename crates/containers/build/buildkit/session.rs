use core::future::ready;
use core::pin::pin;
use std::collections::BTreeMap;
use std::error::Report;
use std::io;
use std::sync::Arc;

use bollard_buildkit_proto::moby::buildkit::secrets::v1::secrets_server::{Secrets, SecretsServer};
use bollard_buildkit_proto::moby::buildkit::secrets::v1::{GetSecretRequest, GetSecretResponse};
use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::buildkit::v1::{BytesMessage, SolveResponse};
use bollard_buildkit_proto::moby::filesync::v1::auth_server::{Auth, AuthServer};
use bollard_buildkit_proto::moby::filesync::v1::file_sync_server::{FileSyncServer, SERVICE_NAME};
use bollard_buildkit_proto::moby::filesync::v1::{
    CredentialsRequest, CredentialsResponse, FetchTokenRequest, FetchTokenResponse, GetTokenAuthorityRequest, GetTokenAuthorityResponse, VerifyTokenAuthorityRequest, VerifyTokenAuthorityResponse,
};
use bytes::Bytes;
use futures::channel::mpsc;
use futures::future::{self, Either};
use futures::{SinkExt, TryFutureExt, TryStreamExt};
use hyper::server::conn::http2;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::service::TowerToHyperService;
use secrecy::{ExposeSecret, SecretString};
use tokio_util::io::{CopyToBytes, SinkWriter, StreamReader};
use tonic::service::Routes;
use tonic::transport::Channel;
use tonic::{Request, Response, Status};
use zirbana_registry::credentials::InvalidHost;
use zirbana_registry::{AuthConfig, Credential, Host};

use crate::buildkit::file_sync::FileTree;
use crate::ecosystems::VariableName;
use crate::errors::BuildError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
pub(super) struct Session {
    pub(super) credentials: AuthConfig,
    pub(super) secrets: Arc<BTreeMap<VariableName, SecretString>>,
}

#[tonic::async_trait]
impl Auth for Session {
    async fn credentials(&self, request: Request<CredentialsRequest>) -> Result<Response<CredentialsResponse>, Status> {
        let host = request.into_inner().host.parse::<Host>().map_err(|error: InvalidHost| Status::invalid_argument(error.to_string()))?;
        let held = self.credentials.find(&host).await.map_err(|error| Status::internal(Report::new(error).to_string()))?;
        let (username, secret) = held.map_or_default(|credential| match credential {
            Credential::Password(user, password) => (user, password),
            Credential::Identity(token) => (String::new(), token),
        });
        Ok(Response::new(CredentialsResponse { username, secret: secret.expose_secret().to_owned() }))
    }

    async fn fetch_token(&self, _: Request<FetchTokenRequest>) -> Result<Response<FetchTokenResponse>, Status> { Err(unserved()) }

    async fn get_token_authority(&self, _: Request<GetTokenAuthorityRequest>) -> Result<Response<GetTokenAuthorityResponse>, Status> { Err(unserved()) }

    async fn verify_token_authority(&self, _: Request<VerifyTokenAuthorityRequest>) -> Result<Response<VerifyTokenAuthorityResponse>, Status> { Err(unserved()) }
}

#[tonic::async_trait]
impl Secrets for Session {
    async fn get_secret(&self, request: Request<GetSecretRequest>) -> Result<Response<GetSecretResponse>, Status> {
        let id = request.into_inner().id;
        let value = self.secrets.get(&id).ok_or_else(|| Status::not_found(format!("secret {id}")))?;
        Ok(Response::new(GetSecretResponse { data: value.expose_secret().as_bytes().to_vec() }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unserved() -> Status { Status::unimplemented("BuildKit fetches registry tokens itself") }

pub(super) async fn serve(
    mut client: ControlClient<Channel>,
    id: &str,
    files: FileTree,
    served: Session,
    solve: impl Future<Output = Result<SolveResponse, BuildError>>,
) -> Result<SolveResponse, BuildError> {
    const WINDOW: u32 = i32::MAX.cast_unsigned();
    let (sender, outgoing) = mpsc::channel(1);
    let mut request = Request::new(outgoing);
    let metadata = request.metadata_mut();
    metadata.insert("x-docker-expose-session-uuid", id.parse().map_err(io::Error::other)?);
    metadata.insert("x-docker-expose-session-grpc-method", format!("/{SERVICE_NAME}/DiffCopy").parse().map_err(io::Error::other)?);
    let incoming = client.session(request).await.map_err(|refused| BuildError::Connection(Box::new(refused)))?.into_inner();
    let reader = StreamReader::new(incoming.map_ok(|message: BytesMessage| Bytes::from(message.data)).map_err(io::Error::other));
    let sink = sender.sink_map_err(io::Error::other).with(|bytes: Bytes| ready(Ok::<_, io::Error>(BytesMessage { data: bytes.into() })));
    let writer = SinkWriter::new(CopyToBytes::new(sink));
    let (_, health) = tonic_health::server::health_reporter();
    let routes = Routes::new(health).add_service(FileSyncServer::new(files)).add_service(AuthServer::new(served.clone())).add_service(SecretsServer::new(served));
    let mut http = http2::Builder::new(TokioExecutor::new());
    http.initial_connection_window_size(WINDOW);
    let session = http.serve_connection(TokioIo::new(tokio::io::join(reader, writer)), TowerToHyperService::new(routes));
    let session = session.map_err(|ended| tracing::warn!(error = %Report::new(ended), "the session of a build ended before it"));
    match future::select(pin!(solve), pin!(session)).await {
        Either::Left((answer, _)) => answer,
        Either::Right((_, solving)) => solving.await,
    }
}
