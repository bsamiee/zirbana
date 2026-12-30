use core::{error::Error, future::pending};

use futures::future::BoxFuture;
use http::{Request, StatusCode, Uri};
use hyper::{body::Incoming, client::conn::http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::io::{AsyncRead, AsyncWrite};
use tonic::{Code, Response, Status, body::Body};
use tonic_health::pb::{HealthCheckRequest, HealthCheckResponse, health_check_response::ServingStatus, health_client::HealthClient};
use tower::{Service, service_fn};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum HealthError {
    #[error("it speaks no HTTP/2 without TLS")]
    Handshake(#[from] hyper::Error),
    #[error("its health service refused to answer")]
    Refused(#[source] Box<Status>),
    #[error("it answered {}", _0.as_str_name())]
    NotServing(ServingStatus),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn grpc_health(stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static, service: Option<&str>) -> Result<(), HealthError> {
    let (sender, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(stream)).await?;
    let server = service_fn(move |request: Request<Body>| {
        let mut sender = sender.clone();
        async move {
            let answer = sender.send_request(request).await?;
            match answer.status() {
                StatusCode::OK => Ok(answer),
                status => Err(Box::<dyn Error + Send + Sync>::from(format!("HTTP {status} is no answer of a gRPC server"))),
            }
        }
    });
    let mut client = HealthClient::with_origin(server, Uri::from_static("http://localhost"));
    let answer = tokio::select! {
        answer = check(&mut client, service.unwrap_or_default().to_owned()) => answer,
        never = async { drop(connection.await); pending().await } => never,
    };
    match answer.map(|answer| answer.into_inner().status()) {
        Ok(ServingStatus::Serving) => Ok(()),
        Ok(status) => Err(HealthError::NotServing(status)),
        Err(refused) if service.is_none() && refused.code() == Code::Unimplemented => Ok(()),
        Err(refused) => Err(HealthError::Refused(refused.into())),
    }
}

fn check<S>(client: &mut HealthClient<S>, service: String) -> BoxFuture<'_, Result<Response<HealthCheckResponse>, Status>>
where S: Service<Request<Body>, Response = http::Response<Incoming>, Error = Box<dyn Error + Send + Sync>, Future: Send> + Clone + Send {
    Box::pin(client.check(HealthCheckRequest { service }))
}
