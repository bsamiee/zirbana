use core::future::ready;
use core::mem;
use core::net::{Ipv4Addr, SocketAddr};
use core::pin::pin;
use std::io;
use std::path::Path;
use std::sync::Arc;

use aws_smithy_runtime_api::client::http::{HttpClient, HttpConnector, HttpConnectorFuture, SharedHttpClient, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::orchestrator::HttpRequest;
use aws_smithy_runtime_api::client::result::ConnectorError;
use axum::Router;
use futures::future::{Either, select};
use hyper::body::Incoming;
use hyper::client::conn::http1 as client;
use hyper::server::conn::http1 as server;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use tokio::task::JoinSet;
use tokio_util::net::Listener;
use tokio_util::task::AbortOnDropHandle;

use crate::Line;

// --- [HTTP] ----------------------------------------------------------------------------

pub async fn served(router: Router) -> io::Result<(String, JoinSet<io::Result<()>>)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    Ok((endpoint, JoinSet::from_iter([axum::serve(listener, router).into_future()])))
}

pub fn http(socket: &Path, upstream: &Path, line: &Arc<Line>, is_effect: fn(&Method, &Uri) -> bool) -> io::Result<AbortOnDropHandle<io::Result<()>>> {
    let upstream = upstream.to_owned();
    Ok(relayed(UnixListener::bind(socket)?, move || UnixStream::connect(upstream.clone()), line, is_effect))
}

pub async fn http_over_tcp(upstream: SocketAddr, line: &Arc<Line>, is_effect: fn(&Method, &Uri) -> bool) -> io::Result<(SocketAddr, AbortOnDropHandle<io::Result<()>>)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    Ok((listener.local_addr()?, relayed(listener, move || TcpStream::connect(upstream), line, is_effect)))
}

fn relayed<S, D>(
    mut listener: impl Listener<Io: AsyncRead + AsyncWrite + Send + Unpin + 'static, Addr: Send> + Send + 'static,
    dial: impl Fn() -> D + Clone + Send + Sync + 'static,
    line: &Arc<Line>,
    is_effect: fn(&Method, &Uri) -> bool,
) -> AbortOnDropHandle<io::Result<()>>
where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    D: Future<Output = io::Result<S>> + Send + 'static,
{
    let line = Arc::clone(line);
    AbortOnDropHandle::new(tokio::spawn(async move {
        let mut serving = JoinSet::new();
        loop {
            let (stream, _) = listener.accept().await?;
            let (dial, line) = (dial.clone(), Arc::clone(&line));
            serving.spawn(async move {
                let answer = service_fn(async |request: Request<Incoming>| {
                    let is_counted = is_effect(request.method(), request.uri());
                    let sending = forwarded(dial(), request);
                    if is_counted { line.call(sending, || io::Error::from(io::ErrorKind::ConnectionReset)).await } else { sending.await }
                });
                server::Builder::new().serve_connection(TokioIo::new(stream), answer).with_upgrades().await
            });
        }
    }))
}

async fn forwarded<S>(dialed: impl Future<Output = io::Result<S>>, mut request: Request<Incoming>) -> io::Result<Response<Incoming>>
where S: AsyncRead + AsyncWrite + Send + Unpin + 'static {
    let (mut sender, connection) = client::handshake(TokioIo::new(dialed.await?)).await.map_err(io::Error::other)?;
    tokio::spawn(connection.with_upgrades());
    let caller = hyper::upgrade::on(&mut request);
    let mut response = sender.send_request(request).await.map_err(io::Error::other)?;
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let peer = hyper::upgrade::on(&mut response);
        tokio::spawn(async move {
            let (caller, peer) = tokio::join!(caller, peer);
            copy_bidirectional(&mut TokioIo::new(caller.map_err(io::Error::other)?), &mut TokioIo::new(peer.map_err(io::Error::other)?)).await
        });
    }
    Ok(response)
}

// --- [AWS_SDK] -------------------------------------------------------------------------

#[derive(Debug)]
struct Cut {
    held: SharedHttpConnector,
    line: Arc<Line>,
}

impl HttpConnector for Cut {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let (held, line) = (self.held.clone(), Arc::clone(&self.line));
        HttpConnectorFuture::new(async move {
            let is_counted = !matches!(request.method(), "GET" | "HEAD");
            let sending = async { held.call(request).await };
            if is_counted { line.call(sending, || ConnectorError::io(io::Error::from(io::ErrorKind::ConnectionReset).into())).await } else { sending.await }
        })
    }
}

pub fn sdk(client: SharedHttpClient, line: &Arc<Line>) -> SharedHttpClient {
    let line = Arc::clone(line);
    http_client_fn(move |settings, components| SharedHttpConnector::new(Cut { held: client.http_connector(settings, components), line: Arc::clone(&line) }))
}

// --- [POSTGRESQL] ----------------------------------------------------------------------

pub async fn postgres(upstream: String, line: &Arc<Line>) -> io::Result<(u16, AbortOnDropHandle<io::Result<()>>)> {
    let (listener, line) = (TcpListener::bind(("127.0.0.1", 0)).await?, Arc::clone(line));
    let port = listener.local_addr()?.port();
    let accepting = async move {
        let mut serving = JoinSet::new();
        loop {
            let ((caller, _), server) = (listener.accept().await?, TcpStream::connect(&upstream).await?);
            caller.set_nodelay(true)?;
            server.set_nodelay(true)?;
            let line = Arc::clone(&line);
            serving.spawn(async move {
                let ((mut asked, mut answers), (replies, mut requests)) = (caller.into_split(), server.into_split());
                let mut replies = BufReader::new(replies);
                let sending = pin!(tokio::io::copy(&mut asked, &mut requests));
                let answering = pin!(answered(&mut replies, &mut answers, &line));
                match select(sending, answering).await {
                    Either::Left((sent, _)) => sent.map(drop),
                    Either::Right((ended, _)) => ended,
                }
            });
        }
    };
    Ok((port, AbortOnDropHandle::new(tokio::spawn(accepting))))
}

async fn answered(replies: &mut (impl AsyncRead + Unpin), answers: &mut (impl AsyncWrite + Unpin), line: &Line) -> io::Result<()> {
    let mut held = Vec::new();
    loop {
        let (kind, length) = (replies.read_u8().await?, replies.read_u32().await?);
        held.push(kind);
        held.extend(length.to_be_bytes());
        (&mut *replies).take(u64::from(length) - 4).read_to_end(&mut held).await?;
        match kind {
            b'Z' => {
                let answer = line.call(ready(Ok(mem::take(&mut held))), || io::Error::from(io::ErrorKind::ConnectionReset)).await?;
                answers.write_all(&answer).await?;
            }
            b'R' | b'A' => answers.write_all(&mem::take(&mut held)).await?,
            _ => (),
        }
    }
}
