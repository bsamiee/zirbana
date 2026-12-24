use core::pin::pin;
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;

use bollard_buildkit_proto::moby::buildkit::secrets::v1::secrets_server::{Secrets, SecretsServer};
use bollard_buildkit_proto::moby::buildkit::secrets::v1::{GetSecretRequest, GetSecretResponse};
use bollard_buildkit_proto::moby::buildkit::v1::BytesMessage;
use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::filesync::v1::auth_server::{Auth, AuthServer};
use bollard_buildkit_proto::moby::filesync::v1::file_sync_server::FileSyncServer;
use bollard_buildkit_proto::moby::filesync::v1::{
    CredentialsRequest, CredentialsResponse, FetchTokenRequest, FetchTokenResponse, GetTokenAuthorityRequest, GetTokenAuthorityResponse, VerifyTokenAuthorityRequest, VerifyTokenAuthorityResponse,
};
use bytes::Bytes;
use futures::channel::mpsc;
use futures::{SinkExt, TryStreamExt, future};
use hyper::server::conn::http2;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::service::TowerToHyperService;
use secrecy::{ExposeSecret, SecretString};
use tokio_util::io::{CopyToBytes, SinkWriter, StreamReader};
use tonic::service::Routes;
use tonic::{Request, Response, Status};
use zirbana_registry::credentials::HostCredential;
use zirbana_registry::{AuthConfig, Credential, Host};

use super::Connection;
use crate::buildkit::file_sync::FileTree;
use crate::errors::BuildError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
pub(super) struct Session {
    pub(super) credentials: AuthConfig,
    pub(super) secrets: Arc<BTreeMap<String, SecretString>>,
}

#[tonic::async_trait]
impl Auth for Session {
    async fn credentials(&self, request: Request<CredentialsRequest>) -> Result<Response<CredentialsResponse>, Status> {
        let host = match request.into_inner().host.as_str() {
            "registry-1.docker.io" => Host::DOCKER_HUB,
            host => host.parse().map_err(|error: zirbana_registry::credentials::InvalidHost| Status::invalid_argument(error.to_string()))?,
        };
        let held = self.credentials.find(&host).await.map_err(|error| Status::unavailable(error.to_string()))?;
        let (username, secret) = match held.map(|HostCredential { credential, .. }| credential) {
            Some(Credential::Password(user, password)) => (user, password.expose_secret().to_owned()),
            Some(Credential::Identity(token)) => (String::new(), token.expose_secret().to_owned()),
            Some(Credential::Bearer(_)) | None => (String::new(), String::new()),
        };
        Ok(Response::new(CredentialsResponse { username, secret }))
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

pub(super) async fn serve<T>(mut client: ControlClient<Connection>, id: &str, files: FileTree, served: Session, solve: impl Future<Output = Result<T, BuildError>>) -> Result<T, BuildError> {
    const METHODS: [&str; 4] = ["/grpc.health.v1.Health/Check", "/moby.filesync.v1.FileSync/DiffCopy", "/moby.filesync.v1.Auth/Credentials", "/moby.buildkit.secrets.v1.Secrets/GetSecret"];
    let (sender, outgoing) = mpsc::channel(1);
    let mut request = Request::new(outgoing);
    let metadata = request.metadata_mut();
    metadata.insert("x-docker-expose-session-uuid", id.parse().map_err(io::Error::other)?);
    for method in METHODS {
        metadata.append("x-docker-expose-session-grpc-method", method.parse().map_err(io::Error::other)?);
    }
    let refused = |source: Status| BuildError::Solve { name: id.to_owned(), step: None, output: "".into(), source: Box::new(source) };
    let incoming = client.session(request).await.map_err(refused)?.into_inner();
    let reader = StreamReader::new(incoming.map_ok(|message: BytesMessage| Bytes::from(message.data)).map_err(io::Error::other));
    let sink = sender.sink_map_err(io::Error::other).with(|bytes: Bytes| core::future::ready(Ok::<_, io::Error>(BytesMessage { data: bytes.into() })));
    let writer = SinkWriter::new(CopyToBytes::new(sink));
    let (_, health) = tonic_health::server::health_reporter();
    let routes = Routes::new(health).add_service(FileSyncServer::new(files)).add_service(AuthServer::new(served.clone())).add_service(SecretsServer::new(served));
    let session = http2::Builder::new(TokioExecutor::new()).serve_connection(TokioIo::new(tokio::io::join(reader, writer)), TowerToHyperService::new(routes));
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
