use core::iter;
use core::pin::pin;
use std::collections::BTreeMap;
use std::error::Report;
use std::io;
use std::sync::Arc;

use bollard_buildkit_proto::moby::buildkit::secrets::v1::secrets_server::{Secrets, SecretsServer};
use bollard_buildkit_proto::moby::buildkit::secrets::v1::{GetSecretRequest, GetSecretResponse};
use bollard_buildkit_proto::moby::buildkit::v1::BytesMessage;
use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::filesync::v1::auth_server::{Auth, AuthServer};
use bollard_buildkit_proto::moby::filesync::v1::file_sync_server::{FileSyncServer, SERVICE_NAME};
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
use uuid::Uuid;
use zirbana_registry::credentials::{HostCredential, InvalidHost};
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

impl Session {
    fn token(&self, host: &str) -> Result<&SecretString, Status> {
        match self.credentials.hosts.get(&registry(host)?) {
            Some(Credential::Bearer(token)) => Ok(token),
            Some(Credential::Password(..) | Credential::Identity(_)) | None => Err(Status::unimplemented("BuildKit fetches the tokens of this registry itself")),
        }
    }
}

#[tonic::async_trait]
impl Auth for Session {
    async fn credentials(&self, request: Request<CredentialsRequest>) -> Result<Response<CredentialsResponse>, Status> {
        let host = registry(&request.into_inner().host)?;
        let held = self.credentials.find(&host).await.map_err(|error| Status::internal(Report::new(error).to_string()))?;
        let (username, secret) = match held.map(|HostCredential { credential, .. }| credential) {
            Some(Credential::Password(user, password)) => Ok((user, password.expose_secret().to_owned())),
            Some(Credential::Identity(token)) => Ok((String::new(), token.expose_secret().to_owned())),
            Some(Credential::Bearer(_)) => Err(Status::failed_precondition(format!("registry `{host}` asks for a user and a password, and its credential is a bearer token"))),
            None => Ok((String::new(), String::new())),
        }?;
        Ok(Response::new(CredentialsResponse { username, secret }))
    }

    async fn fetch_token(&self, request: Request<FetchTokenRequest>) -> Result<Response<FetchTokenResponse>, Status> {
        let token = self.token(&request.into_inner().host)?.expose_secret().to_owned();
        Ok(Response::new(FetchTokenResponse { token, ..FetchTokenResponse::default() }))
    }

    async fn get_token_authority(&self, request: Request<GetTokenAuthorityRequest>) -> Result<Response<GetTokenAuthorityResponse>, Status> {
        self.token(&request.into_inner().host)?;
        let public_key = iter::repeat_with(Uuid::new_v4).take(2).flat_map(Uuid::into_bytes).collect();
        Ok(Response::new(GetTokenAuthorityResponse { public_key }))
    }

    async fn verify_token_authority(&self, _: Request<VerifyTokenAuthorityRequest>) -> Result<Response<VerifyTokenAuthorityResponse>, Status> {
        Err(Status::unimplemented("each session fetches its own tokens"))
    }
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

fn registry(host: &str) -> Result<Host, Status> { host.parse().map_err(|error: InvalidHost| Status::invalid_argument(error.to_string())) }

pub(super) async fn serve<T>(
    mut client: ControlClient<Connection>,
    (name, id): (&str, &str),
    files: FileTree,
    served: Session,
    solve: impl Future<Output = Result<T, BuildError>>,
) -> Result<T, BuildError> {
    const WINDOW: u32 = i32::MAX.cast_unsigned();
    let (sender, outgoing) = mpsc::channel(1);
    let mut request = Request::new(outgoing);
    let metadata = request.metadata_mut();
    metadata.insert("x-docker-expose-session-uuid", id.parse().map_err(io::Error::other)?);
    metadata.insert("x-docker-expose-session-grpc-method", format!("/{SERVICE_NAME}/DiffCopy").parse().map_err(io::Error::other)?);
    let refused = |status: Status| BuildError::Solve { name: name.to_owned(), step: None, output: "".into(), status: Box::new(status) };
    let incoming = client.session(request).await.map_err(refused)?.into_inner();
    let reader = StreamReader::new(incoming.map_ok(|message: BytesMessage| Bytes::from(message.data)).map_err(io::Error::other));
    let sink = sender.sink_map_err(io::Error::other).with(|bytes: Bytes| core::future::ready(Ok::<_, io::Error>(BytesMessage { data: bytes.into() })));
    let writer = SinkWriter::new(CopyToBytes::new(sink));
    let (_, health) = tonic_health::server::health_reporter();
    let routes = Routes::new(health).add_service(FileSyncServer::new(files)).add_service(AuthServer::new(served.clone())).add_service(SecretsServer::new(served));
    let mut server = http2::Builder::new(TokioExecutor::new());
    server.initial_connection_window_size(WINDOW);
    let session = server.serve_connection(TokioIo::new(tokio::io::join(reader, writer)), TowerToHyperService::new(routes));
    match future::select(pin!(solve), pin!(session)).await {
        future::Either::Left((result, _)) => result,
        future::Either::Right((ended, solving)) => {
            if let Err(error) = ended {
                tracing::warn!(build = name, error = %Report::new(error), "BuildKit session ended before its build");
            }
            solving.await
        }
    }
}
