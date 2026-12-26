use core::future::ready;
use core::net::{Ipv4Addr, SocketAddr};
use std::{io, path::Path, sync::Arc};

use aws_smithy_runtime_api::client::http::{HttpClient, HttpConnector, HttpConnectorFuture, SharedHttpClient, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::{client::orchestrator::HttpRequest, client::result::ConnectorError};
use axum::Router;
use hyper::{Method, Request, Response, StatusCode, Uri, body::Incoming, client::conn::http1::handshake, server::conn::http1::Builder, service::service_fn};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, copy, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use tokio::task::JoinSet;
use tokio_util::{net::Listener, task::AbortOnDropHandle};

use crate::Line;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct FaultConnector {
    upstream: SharedHttpConnector,
    line: Arc<Line>,
}

impl HttpConnector for FaultConnector {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let (upstream, line) = (self.upstream.clone(), Arc::clone(&self.line));
        HttpConnectorFuture::new(async move {
            match request.method() {
                "GET" | "HEAD" => upstream.call(request).await,
                _ => line.call(async { upstream.call(request).await }, || ConnectorError::io(io::Error::from(io::ErrorKind::ConnectionReset).into())).await,
            }
        })
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [HTTP]

pub async fn served(router: Router) -> io::Result<(String, JoinSet<io::Result<()>>)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    Ok((format!("http://{}", listener.local_addr()?), JoinSet::from_iter([axum::serve(listener, router).into_future()])))
}

pub fn sdk(client: SharedHttpClient, line: &Arc<Line>) -> SharedHttpClient {
    let line = Arc::clone(line);
    http_client_fn(move |settings, components| SharedHttpConnector::new(FaultConnector { upstream: client.http_connector(settings, components), line: Arc::clone(&line) }))
}

pub fn http(socket: &Path, upstream: &Path, line: &Arc<Line>, is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static) -> io::Result<AbortOnDropHandle<io::Result<()>>> {
    let upstream = upstream.to_owned();
    Ok(spawn_proxy(UnixListener::bind(socket)?, move || UnixStream::connect(upstream.clone()), line, is_effect))
}

pub async fn http_over_tcp(upstream: SocketAddr, line: &Arc<Line>, is_effect: fn(&Method, &Uri) -> bool) -> io::Result<(SocketAddr, AbortOnDropHandle<io::Result<()>>)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    Ok((listener.local_addr()?, spawn_proxy(listener, move || TcpStream::connect(upstream), line, is_effect)))
}

fn spawn_proxy<L, D>(
    mut listener: L,
    connect: impl Fn() -> D + Clone + Send + Sync + 'static,
    line: &Arc<Line>,
    is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static,
) -> AbortOnDropHandle<io::Result<()>>
where
    L: Listener<Io: Send + Unpin + 'static, Addr: Send> + Send + 'static,
    D: Future<Output = io::Result<L::Io>> + Send + 'static,
{
    let line = Arc::clone(line);
    AbortOnDropHandle::new(tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            let (stream, _) = listener.accept().await?;
            let (connect, line, is_effect) = (connect.clone(), Arc::clone(&line), is_effect.clone());
            connections.spawn(async move {
                let proxy = service_fn(async |request: Request<Incoming>| {
                    let is_counted = is_effect(request.method(), request.uri());
                    let response = async { forward_request(connect().await?, request).await };
                    if is_counted { line.call(response, || io::Error::from(io::ErrorKind::ConnectionReset)).await } else { response.await }
                });
                Builder::new().serve_connection(TokioIo::new(stream), proxy).with_upgrades().await
            });
        }
    }))
}

async fn forward_request(stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static, mut request: Request<Incoming>) -> io::Result<Response<Incoming>> {
    let (mut sender, connection) = handshake(TokioIo::new(stream)).await.map_err(io::Error::other)?;
    tokio::spawn(connection.with_upgrades());
    let client = hyper::upgrade::on(&mut request);
    let mut response = sender.send_request(request).await.map_err(io::Error::other)?;
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let upstream = hyper::upgrade::on(&mut response);
        tokio::spawn(async move {
            let (client, upstream) = tokio::join!(client, upstream);
            copy_bidirectional(&mut TokioIo::new(client.map_err(io::Error::other)?), &mut TokioIo::new(upstream.map_err(io::Error::other)?)).await
        });
    }
    Ok(response)
}

// --- [POSTGRESQL]

pub async fn postgres(upstream: String, line: &Arc<Line>) -> io::Result<(u16, AbortOnDropHandle<io::Result<()>>)> {
    let (listener, line) = (TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?, Arc::clone(line));
    let port = listener.local_addr()?.port();
    let proxy = tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            let ((mut client, _), mut server) = (listener.accept().await?, TcpStream::connect(&upstream).await?);
            client.set_nodelay(true)?;
            server.set_nodelay(true)?;
            let line = Arc::clone(&line);
            connections.spawn(async move {
                let ((mut client_read, client_write), (server_read, mut server_write)) = (client.split(), server.split());
                tokio::select! {
                    biased;
                    sent = copy(&mut client_read, &mut server_write) => sent.map(drop),
                    received = forward_responses(server_read, client_write, &line) => received,
                }
            });
        }
    });
    Ok((port, AbortOnDropHandle::new(proxy)))
}

async fn forward_responses(server: impl AsyncRead + Unpin, mut client: impl AsyncWrite + Unpin, line: &Line) -> io::Result<()> {
    let (mut server, mut batch) = (BufReader::new(server), Vec::new());
    loop {
        let (kind, length) = (server.read_u8().await?, server.read_u32().await?);
        batch.push(kind);
        batch.extend(length.to_be_bytes());
        (&mut server).take(u64::from(length) - 4).read_to_end(&mut batch).await?;
        match kind {
            b'Z' => line.call(ready(Ok(())), || io::ErrorKind::ConnectionReset).await?,
            b'R' | b'A' => (),
            _ => continue,
        }
        client.write_all(&batch).await?;
        batch.clear();
    }
}
