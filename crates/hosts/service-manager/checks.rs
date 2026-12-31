use core::{error::Error, future::pending, net::SocketAddr, num::NonZero};

use futures::future::BoxFuture;
use http::{Request, StatusCode, Uri, header::HOST, uri::PathAndQuery};
use http_body_util::{BodyExt, Empty};
use hyper::body::{Bytes, Incoming};
use hyper::client::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use nonempty_collections::NEVec;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{Instant, error::Elapsed, timeout_at};
use tonic::{Code, Response, Status, body::Body};
use tonic_health::pb::{HealthCheckRequest, HealthCheckResponse, health_check_response::ServingStatus, health_client::HealthClient};
use tower::{Service, service_fn};
use zirbana_terminal::capture::Capture;

use crate::supervision::Check;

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

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CheckError<E> {
    #[error("the service's process ended")]
    ProcessEnded,
    #[error(transparent)]
    Reach(E),
    #[error("HTTP cannot state its address")]
    Request(#[from] http::Error),
    #[error("it broke off before its answer ended")]
    Exchange(#[from] hyper::Error),
    #[error("it answered {status}: {body}")]
    Answered { status: StatusCode, body: String },
    #[error("it gave no answer")]
    Stalled,
    #[error(transparent)]
    Health(#[from] HealthError),
}

impl<E> From<Elapsed> for CheckError<E> {
    fn from(_: Elapsed) -> Self { Self::Stalled }
}

impl Check {
    pub async fn ask<Stream, E>(
        &self,
        until: Instant,
        connect: impl AsyncFnOnce(NonZero<u16>) -> Result<(SocketAddr, Stream), E>,
        run: impl AsyncFnOnce(&NEVec<String>) -> Result<(), E>,
    ) -> Result<(), CheckError<E>>
    where
        Stream: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let reached = async |port: NonZero<u16>| timeout_at(until, connect(port)).await?.map_err(CheckError::Reach);
        match self {
            Self::Tcp(port) => reached(*port).await.map(drop),
            Self::Http { port, path } => {
                let (address, stream) = reached(*port).await?;
                fetch(stream, address, path, until).await
            }
            Self::Grpc { port, service } => {
                let (_, stream) = reached(*port).await?;
                Ok(timeout_at(until, grpc_health(stream, service.as_deref())).await??)
            }
            Self::Command(words) => timeout_at(until, run(words)).await?.map_err(CheckError::Reach),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn fetch<E>(stream: impl AsyncRead + AsyncWrite + Unpin, address: SocketAddr, path: &str, until: Instant) -> Result<(), CheckError<E>> {
    let path = PathAndQuery::try_from(path).map_err(http::Error::from)?;
    let request = Request::get(path).header(HOST, address.to_string()).body(Empty::<Bytes>::new())?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
    let exchange = async {
        let mut answer = timeout_at(until, sender.send_request(request)).await??;
        let status = answer.status();
        let mut body = Capture::default();
        while status >= StatusCode::BAD_REQUEST
            && let Ok(Some(Ok(frame))) = timeout_at(until, answer.body_mut().frame()).await
        {
            frame.data_ref().into_iter().for_each(|data| body.push(data));
        }
        (status < StatusCode::BAD_REQUEST).ok_or_else(|| CheckError::Answered { status, body: String::from_utf8_lossy_owned(body.finish().into()) })
    };
    tokio::select! {
        answered = exchange => answered,
        never = async { drop(connection.await); pending().await } => never,
    }
}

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
