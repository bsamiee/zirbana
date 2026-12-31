use core::future::{pending, ready};
use core::net::{Ipv4Addr, SocketAddr};
use core::pin::pin;
use std::{io, path::Path, sync::Arc};

use aws_smithy_runtime_api::client::http::{HttpClient, HttpConnector, HttpConnectorFuture, SharedHttpClient, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::{client::orchestrator::HttpRequest, client::result::ConnectorError};
use axum::Router;
use futures::TryStreamExt;
use hyper::client::conn::{http1, http2};
use hyper::{Method, Request, Response, Uri, Version, body::Incoming, service::service_fn, upgrade::OnUpgrade};
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::{server::conn::auto, service::TowerToHyperService};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, copy, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use tokio::sync::{Mutex, OnceCell};
use tokio::task::JoinSet;
use tokio_util::{codec::LengthDelimitedCodec, net::Listener, task::AbortOnDropHandle};

use crate::Failpoint;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct FaultConnector {
    upstream: SharedHttpConnector,
    point: Arc<Failpoint>,
}

impl HttpConnector for FaultConnector {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        match request.method() {
            "GET" | "HEAD" => self.upstream.call(request),
            _ => {
                let (upstream, point) = (self.upstream.clone(), Arc::clone(&self.point));
                HttpConnectorFuture::new(async move { point.request(async { upstream.call(request).await }, || ConnectorError::io(io::Error::from(io::ErrorKind::ConnectionReset).into())).await })
            }
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub async fn serve<L, F>(mut listener: L, accept: impl Fn(L::Io) -> F) -> io::Result<()>
where
    L: Listener,
    F: Future<Output: Send + 'static> + Send + 'static,
{
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            Some(done) = connections.join_next() => drop(done.map_err(io::Error::other)?),
            incoming = listener.accept() => {
                connections.spawn(accept(incoming?.0));
            }
        }
    }
}

async fn while_connected(point: Arc<Failpoint>, transfer: impl Future<Output = io::Result<()>>) -> io::Result<()> {
    if point.is_crash() { point.run(transfer).await.transpose().map(drop) } else { transfer.await }
}

// --- [UNIX_SOCKETS]

pub fn relay(socket: &Path, upstream: &Path) -> io::Result<AbortOnDropHandle<io::Result<()>>> {
    let upstream = upstream.to_owned();
    let proxy = serve(UnixListener::bind(socket)?, move |mut stream| {
        let connecting = UnixStream::connect(upstream.clone());
        async move { copy_bidirectional(&mut stream, &mut connecting.await?).await }
    });
    Ok(AbortOnDropHandle::new(tokio::spawn(proxy)))
}

// --- [HTTP]

pub async fn served(router: Router) -> io::Result<(String, JoinSet<io::Result<()>>)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let service = TowerToHyperService::new(router);
    let server = auto::Builder::new(TokioExecutor::new());
    let requests = serve(listener, move |stream| server.serve_connection_with_upgrades(TokioIo::new(stream), service.clone()).into_owned());
    Ok((endpoint, JoinSet::from_iter([requests])))
}

pub fn sdk(client: SharedHttpClient, point: &Arc<Failpoint>) -> SharedHttpClient {
    let point = Arc::clone(point);
    http_client_fn(move |settings, components| SharedHttpConnector::new(FaultConnector { upstream: client.http_connector(settings, components), point: Arc::clone(&point) }))
}

pub fn http(socket: &Path, upstream: &Path, point: &Arc<Failpoint>, is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static) -> io::Result<AbortOnDropHandle<io::Result<()>>> {
    let upstream = upstream.to_owned();
    Ok(http_proxy(UnixListener::bind(socket)?, move || UnixStream::connect(upstream.clone()), Arc::clone(point), is_effect))
}

pub async fn http_over_tcp(
    upstream: SocketAddr,
    point: &Arc<Failpoint>,
    is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static,
) -> io::Result<(SocketAddr, AbortOnDropHandle<io::Result<()>>)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    Ok((listener.local_addr()?, http_proxy(listener, move || TcpStream::connect(upstream), Arc::clone(point), is_effect)))
}

fn http_proxy<L, D>(
    listener: L,
    connect: impl Fn() -> D + Clone + Send + Sync + 'static,
    point: Arc<Failpoint>,
    is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static,
) -> AbortOnDropHandle<io::Result<()>>
where
    L: Listener<Io: Send + Unpin + 'static, Addr: Send> + Send + 'static,
    D: Future<Output = io::Result<L::Io>> + Send + 'static,
{
    let mut http = auto::Builder::new(TokioExecutor::new());
    http.http1().half_close(true);
    let server = serve(listener, move |stream| {
        let drivers = Arc::new(Mutex::new(JoinSet::new()));
        let multiplexed = Arc::new(OnceCell::new());
        let (connect, point, is_effect, active) = (connect.clone(), Arc::clone(&point), is_effect.clone(), Arc::clone(&drivers));
        let proxy = service_fn(move |mut request: Request<Incoming>| {
            let is_effect = is_effect(request.method(), request.uri());
            let (connect, point, active) = (connect.clone(), Arc::clone(&point), Arc::clone(&active));
            let multiplexed = Arc::clone(&multiplexed);
            async move {
                let client = request.extensions_mut().remove::<OnUpgrade>();
                let send = forward_request(connect, request, &multiplexed, &active);
                let mut response = if is_effect { point.request(send, || io::Error::from(io::ErrorKind::ConnectionReset)).await } else { send.await }?;
                let upgrade = client.zip(response.extensions_mut().remove::<OnUpgrade>());
                active.lock().await.extend(upgrade.map(|ends| while_connected(point, tunnel(ends))));
                Ok::<_, io::Error>(response)
            }
        });
        let connection = http.serve_connection_with_upgrades(TokioIo::new(stream), proxy).into_owned();
        async move {
            connection.await.map_err(io::Error::other)?;
            let mut drivers = core::mem::take(&mut *drivers.lock().await);
            while let Some(done) = drivers.join_next().await {
                done.map_err(io::Error::other)??;
            }
            Ok::<_, io::Error>(())
        }
    });
    AbortOnDropHandle::new(tokio::spawn(server))
}

async fn forward_request<Stream: AsyncRead + AsyncWrite + Send + Unpin + 'static, D: Future<Output = io::Result<Stream>>>(
    connect: impl FnOnce() -> D,
    request: Request<Incoming>,
    multiplexed: &OnceCell<http2::SendRequest<Incoming>>,
    drivers: &Mutex<JoinSet<io::Result<()>>>,
) -> io::Result<Response<Incoming>> {
    match request.version() {
        Version::HTTP_2 => {
            let sender = multiplexed
                .get_or_try_init(async || {
                    let stream = TokioIo::new(connect().await?);
                    let (sender, connection) = http2::handshake(TokioExecutor::new(), stream).await.map_err(io::Error::other)?;
                    drivers.lock().await.spawn(async move { connection.await.map_err(io::Error::other) });
                    Ok::<_, io::Error>(sender)
                })
                .await?;
            sender.clone().send_request(request).await
        }
        _ => {
            let stream = TokioIo::new(connect().await?);
            let (mut sender, connection) = http1::handshake(stream).await.map_err(io::Error::other)?;
            {
                let mut active = drivers.lock().await;
                while let Some(done) = active.try_join_next() {
                    drop(done.map_err(io::Error::other)?);
                }
                active.spawn(async move { connection.with_upgrades().await.map_err(io::Error::other) })
            };
            sender.send_request(request).await
        }
    }
    .map_err(io::Error::other)
}

async fn tunnel((client, upstream): (OnUpgrade, OnUpgrade)) -> io::Result<()> {
    let (client, upstream) = tokio::join!(client, upstream);
    copy_bidirectional(&mut TokioIo::new(client.map_err(io::Error::other)?), &mut TokioIo::new(upstream.map_err(io::Error::other)?)).await.map(drop)
}

// --- [POSTGRESQL]

pub async fn postgres(upstream: String, point: &Arc<Failpoint>) -> io::Result<(u16, AbortOnDropHandle<io::Result<()>>)> {
    const TLS_REQUEST: u64 = (0x8 << 32) | 0x4D2_162F;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = listener.local_addr()?.port();
    let answers = Arc::clone(point);
    let proxy = serve(listener, move |mut client| {
        let (answers, upstream) = (Arc::clone(&answers), upstream.clone());
        async move {
            let mut server = TcpStream::connect(upstream).await?;
            client.set_nodelay(true)?;
            server.set_nodelay(true)?;
            let opening = client.read_u64().await?;
            server.write_u64(opening).await?;
            if opening == TLS_REQUEST {
                client.write_u8(server.read_u8().await?).await?;
            }
            let ((mut client_read, client_write), (server_read, mut server_write)) = (client.split(), server.split());
            let mut responses = pin!(forward_responses(server_read, client_write, &answers));
            tokio::select! {
                biased;
                () = answers.silenced.notified() => pending().await,
                received = &mut responses => received,
                sent = copy(&mut client_read, &mut server_write) => {
                    sent?;
                    server_write.shutdown().await?;
                    responses.await
                }
            }
        }
    });
    Ok((port, AbortOnDropHandle::new(tokio::spawn(while_connected(Arc::clone(point), proxy)))))
}

async fn forward_responses(server: impl AsyncRead + Unpin, mut client: impl AsyncWrite + Unpin, point: &Failpoint) -> io::Result<()> {
    let mut messages = LengthDelimitedCodec::builder().length_field_offset(1).length_adjustment(1).num_skip(0).max_frame_length(usize::MAX).new_read(server);
    let mut batch = Vec::new();
    while let Some(message) = messages.try_next().await? {
        batch.extend_from_slice(&message);
        match message.first() {
            Some(b'Z') => point.call(ready(Ok(())), || io::ErrorKind::ConnectionReset).await?,
            Some(b'R' | b'A' | b'G' | b'H' | b'W' | b'd' | b'c') => (),
            _ => continue,
        }
        client.write_all(&batch).await?;
        batch.clear();
    }
    client.write_all(&batch).await
}
