use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::{error::Error, future::pending, num::NonZero};

use futures::future::{self, BoxFuture, Either};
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

impl<E> CheckError<E> {
    pub(crate) const fn is_answer(&self) -> bool { matches!(self, Self::Answered { .. } | Self::Health(HealthError::NotServing(_) | HealthError::Refused(_))) }
}

impl<E> From<Elapsed> for CheckError<E> {
    fn from(_: Elapsed) -> Self { Self::Stalled }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Check {
    pub async fn ask<Stream, E, Connecting>(
        &self,
        address: Option<IpAddr>,
        until: Instant,
        connect: impl Fn(SocketAddr) -> Connecting,
        run: impl AsyncFnOnce(&NEVec<String>) -> Result<(), E>,
    ) -> Result<(), CheckError<E>>
    where
        Stream: AsyncRead + AsyncWrite + Send + Unpin + 'static,
        Connecting: Future<Output = Result<Stream, E>>,
    {
        let connect = &connect;
        let reached = async |server: SocketAddr| timeout_at(until, connect(server)).await?.map_err(CheckError::Reach);
        match self {
            Self::Tcp(port) => first_good_answer(address, *port, async |server| reached(server).await.map(drop)).await,
            Self::Http { port, path } => first_good_answer(address, *port, async |server| fetch(reached(server).await?, server, path, until).await).await,
            Self::Grpc { port, service } => {
                let asking = async |server| Ok::<_, CheckError<E>>(timeout_at(until, grpc_health(reached(server).await?, service.as_deref())).await??);
                first_good_answer(address, *port, asking).await
            }
            Self::Command(words) => timeout_at(until, run(words)).await?.map_err(CheckError::Reach),
        }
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

pub(crate) async fn first_good_answer<E, Asking>(address: Option<IpAddr>, port: NonZero<u16>, ask: impl Fn(SocketAddr) -> Asking) -> Result<(), CheckError<E>>
where Asking: Future<Output = Result<(), CheckError<E>>> {
    let server = |address| SocketAddr::new(address, port.get());
    let Some(address) = address else {
        let [six, four] = [IpAddr::from(Ipv6Addr::LOCALHOST), Ipv4Addr::LOCALHOST.into()].map(|loopback| Box::pin(ask(server(loopback))));
        return match future::select(six, four).await {
            Either::Left((Err(first), other)) | Either::Right((Err(first), other)) => other.await.map_err(|last| if last.is_answer() || matches!(first, CheckError::Reach(_)) { last } else { first }),
            ready => ready.factor_first().0,
        };
    };
    ask(server(address)).await
}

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

fn check<S>(client: &mut HealthClient<S>, service: String) -> BoxFuture<'_, Result<Response<HealthCheckResponse>, Status>>
where S: Service<Request<Body>, Response = http::Response<Incoming>, Error = Box<dyn Error + Send + Sync>, Future: Send> + Clone + Send {
    Box::pin(client.check(HealthCheckRequest { service }))
}
