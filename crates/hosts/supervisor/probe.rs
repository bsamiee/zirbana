use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;

use futures::{FutureExt, future};
use http::header::HOST;
use http::{Request, StatusCode};
use http_body_util::BodyExt;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio::time::{self, Instant};
use tokio_util::either::Either;
use zirbana_document::host::Scope;
use zirbana_document::process::{Http, HttpPath, Probe, Ready};
use zirbana_ssh::error::SshError;

use crate::endpoint::{command, ran, succeeded};
use crate::error::Call;
use crate::endpoint::Endpoint;
use crate::error::SupervisorError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn wait(on: Endpoint<'_>, scope: Scope, name: &str, ready: &Ready<NonZero<u16>>) -> Result<(), SupervisorError> {
    async fn reached(on: Endpoint<'_>, port: NonZero<u16>, path: Option<&HttpPath>) -> Result<(), SupervisorError> {
        let call = || Call::Probe { port };
        let [v4, v6] = [IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)].map(|address| SocketAddr::new(address, port.get()));
        let (stream, at) = match on {
            Endpoint::Here(_) => {
                let stream = TcpStream::connect(&[v4, v6][..]).await.map_err(|source| SupervisorError::Connect { call: call(), source })?;
                let at = stream.peer_addr().map_err(|source| SupervisorError::Connect { call: call(), source })?;
                (Either::Left(stream), at)
            }
            Endpoint::Machine(machine) => {
                let opened = match machine.direct_tcp(v4).await {
                    Err(SshError::ChannelOpen { .. }) => machine.direct_tcp(v6).await.map(|stream| (stream, v6)),
                    opened => opened.map(|stream| (stream, v4)),
                };
                let (stream, at) = opened?;
                (Either::Right(stream), at)
            }
        };
        if let Some(path) = path {
            let request = Request::get(path.as_ref()).header(HOST, at.to_string()).body(String::new()).map_err(|source| SupervisorError::Request { call: call(), source })?;
            let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.map_err(|source| SupervisorError::Exchange { call: call(), source })?;
            let exchange = async {
                let answer = sender.send_request(request).await?;
                let status = answer.status();
                match status < StatusCode::BAD_REQUEST {
                    true => Ok((status, String::new())),
                    false => {
                        let mut body = answer.into_body();
                        let frame = body.frame().now_or_never().flatten().transpose()?;
                        let body = frame.and_then(|frame| frame.into_data().ok()).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default();
                        Ok::<_, hyper::Error>((status, body))
                    }
                }
            };
            let answer = match future::select(pin!(exchange), pin!(connection)).await {
                future::Either::Left((answer, _)) => answer,
                future::Either::Right((Err(closed), _)) => Err(closed),
                future::Either::Right((Ok(()), pending)) => pending.await,
            };
            let (status, body) = answer.map_err(|source| SupervisorError::Exchange { call: call(), source })?;
            (status < StatusCode::BAD_REQUEST).ok_or_else(|| SupervisorError::Answered { call: call(), status, body })
        } else {
            Ok(())
        }
    }
    match ready {
        Ready::Notify => Ok(()),
        Ready::Probe { probe, within } => {
            let within = Duration::from(*within);
            let executable = |exec: &nonempty_collections::NEVec<String>| {
                let mut called = command(on, scope, exec.first());
                called.args(exec.iter().skip(1));
                called
            };
            let call = match probe {
                Probe::Tcp(port) | Probe::Http(Http { port, path: _ }) => Call::Probe { port: *port },
                Probe::Exec(exec) => Call::Command { command: format!("{:?}", executable(exec).as_std()) },
            };
            let attempt = async || match probe {
                Probe::Tcp(port) => reached(on, *port, None).await,
                Probe::Http(Http { port, path }) => reached(on, *port, Some(path)).await,
                Probe::Exec(exec) => succeeded(on, ran(on, &mut executable(exec), &[]).await?).map(drop),
            };
            let started = Instant::now();
            let mut last = None;
            let ready = time::timeout(within, async {
                loop {
                    match attempt().await {
                        Ok(()) => break,
                        Err(failed) => last = Some(failed),
                    }
                    time::sleep(started.elapsed().min(within.saturating_sub(started.elapsed()))).await;
                }
            })
            .await;
            ready.map_err(|_| {
                let source = last.unwrap_or(SupervisorError::Stalled { call, within });
                SupervisorError::Missed { name: name.to_owned(), within, source: Box::new(source) }
            })
        }
    }
}
