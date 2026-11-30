use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;

use bytes::Bytes;
use futures::future;
use http::header::HOST;
use http::{Request, Response, StatusCode};
use http_body_util::BodyExt as _;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant, MissedTickBehavior};
use tokio_util::either::Either;
use zirbana_document::{Http, HttpPath, Probe, Ready, Scope};

use crate::control::{command, os, ran, succeeded};
use crate::{Call, Endpoint, SupervisorError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn answered(on: Endpoint<'_>, scope: Scope, name: &str, ready: &Ready<NonZero<u16>>) -> Result<(), SupervisorError> {
    const TRY: Duration = Duration::from_secs(1);
    async fn reached(on: Endpoint<'_>, port: NonZero<u16>, path: Option<&HttpPath>, within: Duration) -> Result<(), SupervisorError> {
        let call = || Call::Probe { port };
        let [v4, v6] = [IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)].map(|address| SocketAddr::new(address, port.get()));
        let tried = async {
            let (stream, at) = match on {
                Endpoint::Here(_) => {
                    let stream = TcpStream::connect(&[v4, v6][..]).await.map_err(|source| SupervisorError::Connect { call: call(), source })?;
                    let at = stream.peer_addr().map_err(|source| SupervisorError::Connect { call: call(), source })?;
                    (Either::Left(stream), at)
                }
                Endpoint::Machine(machine) => {
                    let opened = match zirbana_ssh::direct(machine, v4).await {
                        Err(zirbana_ssh::SshError::ChannelOpen { host: _, address: _ }) => zirbana_ssh::direct(machine, v6).await.map(|stream| (stream, v6)),
                        opened => opened.map(|stream| (stream, v4)),
                    };
                    let (stream, at) = opened?;
                    (Either::Right(stream), at)
                }
            };
            let Some(path) = path else { return Ok::<_, SupervisorError>(()) };
            let request = Request::get(path.as_ref()).header(HOST, at.to_string()).body(String::new()).map_err(|source| SupervisorError::Request { call: call(), source })?;
            let answer = exchanged(stream, &call(), request).await?;
            (answer.status() < StatusCode::BAD_REQUEST).ok_or_else(|| SupervisorError::Answered { call: call(), status: answer.status(), body: String::from_utf8_lossy(answer.body()).into_owned() })
        };
        time::timeout(within, tried).await.map_err(|Elapsed { .. }| SupervisorError::Stalled { call: call(), within }).flatten()
    }
    let (probe, within) = match ready {
        Ready::Probe { probe, within } => (probe, Duration::from(*within)),
        Ready::Notify => return Ok(()),
    };
    let ends = Instant::now() + within;
    let mut ticks = time::interval(TRY);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let left = ends.saturating_duration_since(Instant::now()).max(TRY);
        let tried = match probe {
            Probe::Tcp(port) => reached(on, *port, None, left).await,
            Probe::Http(Http { port, path }) => reached(on, *port, Some(path), left).await,
            Probe::Exec(exec) => {
                let mut checking = command(on, scope, "env");
                checking.arg(format!("PATH={}", os(on).default_path())).args(exec.iter());
                let stalled = SupervisorError::Stalled { call: Call::Command { command: format!("{:?}", checking.as_std()) }, within: left };
                time::timeout(left, ran(on, &mut checking, &[])).await.map_err(|Elapsed { .. }| stalled).flatten().and_then(|answer| succeeded(on, answer)).map(drop)
            }
        };
        let Err(last) = tried else { return Ok(()) };
        if Instant::now() >= ends {
            return Err(SupervisorError::Missed { name: name.to_owned(), within, source: Box::new(last) });
        }
    }
}

pub(crate) async fn exchanged<S>(stream: S, call: &Call, request: Request<String>) -> Result<Response<Bytes>, SupervisorError>
where S: AsyncRead + AsyncWrite + Unpin {
    let broken = |source| SupervisorError::Exchange { call: call.clone(), source };
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.map_err(broken)?;
    let exchange = async {
        let (head, body) = sender.send_request(request).await?.into_parts();
        Ok::<_, hyper::Error>(Response::from_parts(head, body.collect().await?.to_bytes()))
    };
    let answer = match future::select(pin!(exchange), pin!(connection)).await {
        future::Either::Left((answer, _)) => answer,
        future::Either::Right((Err(closed), _)) => Err(closed),
        future::Either::Right((Ok(()), pending)) => pending.await,
    };
    answer.map_err(broken)
}
