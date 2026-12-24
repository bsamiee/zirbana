use core::pin::pin;
use std::collections::BTreeMap;
use std::io;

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
use tonic::server::NamedService;
use tonic::service::Routes;
use tonic::{Request, Response, Status};
use zirbana_registry::{AuthConfig, Credential, Host, RegistryError};

use super::Connection;
use crate::buildkit::file_sync::FileTree;
use crate::errors::BuildError;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Session {
    pub(super) files: FileTree,
    pub(super) credentials: Vec<AuthConfig>,
    pub(super) secrets: BTreeMap<String, SecretString>,
}

struct Registries(Vec<AuthConfig>);

impl Registries {
    async fn find(&self, host: &Host) -> Result<Option<Credential>, RegistryError> {
        for config in &self.0 {
            if let Some(held) = config.find(host).await? {
                return Ok(Some(held));
            }
        }
        Ok(None)
    }
}

#[tonic::async_trait]
impl Auth for Registries {
    async fn credentials(&self, request: Request<CredentialsRequest>) -> Result<Response<CredentialsResponse>, Status> {
        let host = match request.into_inner().host.as_str() {
            "registry-1.docker.io" => Host::DOCKER_HUB,
            host => host.parse().map_err(|error: zirbana_registry::credentials::InvalidHost| Status::invalid_argument(error.to_string()))?,
        };
        let (username, secret) = match self.find(&host).await.map_err(|error| Status::unavailable(error.to_string()))? {
            Some(Credential::Password(user, password)) => (user, password.expose_secret().to_owned()),
            Some(Credential::Identity(token)) => (String::new(), token.expose_secret().to_owned()),
            Some(Credential::Bearer(_)) | None => return Ok(Response::new(CredentialsResponse::default())),
        };
        Ok(Response::new(CredentialsResponse { username, secret }))
    }

    async fn fetch_token(&self, _: Request<FetchTokenRequest>) -> Result<Response<FetchTokenResponse>, Status> { Err(Status::unimplemented("BuildKit fetches registry tokens itself")) }

    async fn get_token_authority(&self, _: Request<GetTokenAuthorityRequest>) -> Result<Response<GetTokenAuthorityResponse>, Status> {
        Err(Status::unimplemented("BuildKit fetches registry tokens itself"))
    }

    async fn verify_token_authority(&self, _: Request<VerifyTokenAuthorityRequest>) -> Result<Response<VerifyTokenAuthorityResponse>, Status> {
        Err(Status::unimplemented("BuildKit fetches registry tokens itself"))
    }
}

struct Values(BTreeMap<String, SecretString>);

#[tonic::async_trait]
impl Secrets for Values {
    async fn get_secret(&self, request: Request<GetSecretRequest>) -> Result<Response<GetSecretResponse>, Status> {
        let id = request.into_inner().id;
        let value = self.0.get(&id).ok_or_else(|| Status::not_found(format!("secret {id}")))?;
        Ok(Response::new(GetSecretResponse { data: value.expose_secret().as_bytes().to_vec() }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn serve<T>(
    mut client: ControlClient<Connection>,
    id: &str,
    Session { files, credentials, secrets }: Session,
    solve: impl Future<Output = Result<T, BuildError>>,
) -> Result<T, BuildError> {
    fn methods<S: NamedService>(service: S, names: &[&str]) -> (S, Vec<String>) { (service, names.iter().map(|name| format!("/{}/{name}", S::NAME)).collect()) }
    let (_, health) = tonic_health::server::health_reporter();
    let (health, checked) = methods(health, &["Check"]);
    let (files, synced) = methods(FileSyncServer::new(files), &["DiffCopy"]);
    let (registries, signed) = methods(AuthServer::new(Registries(credentials)), &["Credentials"]);
    let (values, read) = methods(SecretsServer::new(Values(secrets)), &["GetSecret"]);
    let (sender, outgoing) = mpsc::channel(1);
    let mut request = Request::new(outgoing);
    let metadata = request.metadata_mut();
    metadata.insert("x-docker-expose-session-uuid", id.parse().map_err(io::Error::other)?);
    for method in [checked, synced, signed, read].into_iter().flatten() {
        metadata.append("x-docker-expose-session-grpc-method", method.parse().map_err(io::Error::other)?);
    }
    let refused = |source: Status| BuildError::Solve { name: id.to_owned(), step: None, output: "".into(), source: Box::new(source) };
    let incoming = client.session(request).await.map_err(refused)?.into_inner();
    let reader = StreamReader::new(incoming.map_ok(|message: BytesMessage| Bytes::from(message.data)).map_err(io::Error::other));
    let sink = sender.sink_map_err(io::Error::other).with(|bytes: Bytes| core::future::ready(Ok::<_, io::Error>(BytesMessage { data: bytes.into() })));
    let writer = SinkWriter::new(CopyToBytes::new(sink));
    let routes = TowerToHyperService::new(Routes::new(health).add_service(files).add_service(registries).add_service(values));
    let session = http2::Builder::new(TokioExecutor::new()).serve_connection(TokioIo::new(tokio::io::join(reader, writer)), routes);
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
