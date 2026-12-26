use core::future::ready;
use std::{collections::BTreeMap, error::Report, io, sync::Arc};

use bollard_buildkit_proto::moby::buildkit::secrets::v1::secrets_server::{self, Secrets, SecretsServer};
use bollard_buildkit_proto::moby::buildkit::secrets::v1::{GetSecretRequest, GetSecretResponse};
use bollard_buildkit_proto::moby::filesync::v1::auth_server::{self, Auth, AuthServer};
use bollard_buildkit_proto::moby::filesync::v1::file_sync_server::{self, FileSyncServer};
use bollard_buildkit_proto::moby::filesync::v1::{
    CredentialsRequest, CredentialsResponse, FetchTokenRequest, FetchTokenResponse, GetTokenAuthorityRequest, GetTokenAuthorityResponse, VerifyTokenAuthorityRequest, VerifyTokenAuthorityResponse,
};
use bollard_buildkit_proto::{moby::buildkit::v1::BytesMessage, moby::buildkit::v1::control_client::ControlClient};
use bytes::Bytes;
use futures::{SinkExt, StreamExt, TryStreamExt, channel::mpsc, future::BoxFuture};
use hyper::rt::Executor;
use hyper::server::conn::http2;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use secrecy::{ExposeSecret, SecretString};
use tokio_util::io::{CopyToBytes, SinkWriter, StreamReader};
use tonic::{Request, Response, Status, service::Routes, transport::Channel};
use zirbana_registry::{AuthConfig, Credential, Host, credentials::InvalidHost};

use super::file_sync::FileTree;
use crate::errors::BuildError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
struct Requests(mpsc::UnboundedSender<BoxFuture<'static, ()>>);

impl<F: Future<Output = ()> + Send + 'static> Executor<F> for Requests {
    fn execute(&self, request: F) { drop(self.0.unbounded_send(Box::pin(request))) }
}

#[derive(Clone)]
pub(super) struct Session {
    pub(super) credentials: AuthConfig,
    pub(super) secrets: Arc<BTreeMap<String, SecretString>>,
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

    async fn fetch_token(&self, _: Request<FetchTokenRequest>) -> Result<Response<FetchTokenResponse>, Status> { Err(unsupported_token_rpc()) }

    async fn get_token_authority(&self, _: Request<GetTokenAuthorityRequest>) -> Result<Response<GetTokenAuthorityResponse>, Status> { Err(unsupported_token_rpc()) }

    async fn verify_token_authority(&self, _: Request<VerifyTokenAuthorityRequest>) -> Result<Response<VerifyTokenAuthorityResponse>, Status> { Err(unsupported_token_rpc()) }
}

#[tonic::async_trait]
impl Secrets for Session {
    async fn get_secret(&self, request: Request<GetSecretRequest>) -> Result<Response<GetSecretResponse>, Status> {
        let id = request.into_inner().id;
        let value = self.secrets.get(&id).ok_or_else(|| Status::not_found(format!("secret {id}")))?;
        Ok(Response::new(GetSecretResponse { data: value.expose_secret().as_bytes().to_vec() }))
    }
}

impl Session {
    pub(super) async fn serve(self, id: &str, files: FileTree, mut client: ControlClient<Channel>) -> Result<impl Future<Output = Status> + use<>, BuildError> {
        const WINDOW: u32 = i32::MAX.cast_unsigned();
        let (sender, outgoing) = mpsc::channel(1);
        let mut request = Request::new(outgoing);
        let metadata = request.metadata_mut();
        metadata.insert("x-docker-expose-session-uuid", id.parse().map_err(io::Error::other)?);
        for (service, method) in [(file_sync_server::SERVICE_NAME, "DiffCopy"), (auth_server::SERVICE_NAME, "Credentials"), (secrets_server::SERVICE_NAME, "GetSecret")] {
            metadata.append("x-docker-expose-session-grpc-method", format!("/{service}/{method}").parse().map_err(io::Error::other)?);
        }
        let incoming = client.session(request).await.map_err(|refused| BuildError::Connection(Box::new(refused)))?.into_inner();
        let reader = StreamReader::new(incoming.map_ok(|message: BytesMessage| Bytes::from(message.data)).map_err(io::Error::other));
        let sink = sender.sink_map_err(io::Error::other).with(|bytes: Bytes| ready(Ok::<_, io::Error>(BytesMessage { data: bytes.into() })));
        let writer = SinkWriter::new(CopyToBytes::new(sink));
        let (_, health) = tonic_health::server::health_reporter();
        let routes = Routes::new(health).add_service(FileSyncServer::new(files)).add_service(AuthServer::new(self.clone())).add_service(SecretsServer::new(self));
        let (requests, dispatched) = mpsc::unbounded();
        let mut http = http2::Builder::new(Requests(requests));
        http.initial_connection_window_size(WINDOW);
        let session = http.serve_connection(TokioIo::new(tokio::io::join(reader, writer)), TowerToHyperService::new(routes));
        Ok(async move {
            tokio::select! {
                result = session => match result {
                    Ok(()) => Status::unavailable("BuildKit closed the build session"),
                    Err(error) => Status::from_error(Box::new(error)),
                },
                () = dispatched.for_each_concurrent(None, core::convert::identity) => Status::unavailable("BuildKit stopped requesting build inputs"),
            }
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unsupported_token_rpc() -> Status { Status::unimplemented("BuildKit fetches registry tokens itself") }
