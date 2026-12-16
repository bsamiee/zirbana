use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;

use futures::{TryStreamExt as _, future, stream};
use http::header::HOST;
use http::{Request, Response, StatusCode};
use http_body_util::BodyExt as _;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant};
use tokio_util::either::Either;
use zirbana_document::{Http, HttpPath, Probe, Ready, Scope};
use zirbana_ssh::SshError;

use crate::control::{command, os, ran, succeeded};
use crate::{Call, Endpoint, SupervisorError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn answered(on: Endpoint<'_>, scope: Scope, name: &str, ready: &Ready<NonZero<u16>>) -> Result<(), SupervisorError> {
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
                let opened = match zirbana_ssh::direct(machine, v4).await {
                    Err(SshError::ChannelOpen { host: _, address: _ }) => zirbana_ssh::direct(machine, v6).await.map(|stream| (stream, v6)),
                    opened @ (Ok(_)
                    | Err(
                        SshError::HostKey { host: _, kept: _, presented: _ }
                        | SshError::Login { host: _, user: _ }
                        | SshError::Unreached { host: _, source: _ }
                        | SshError::Forward { host: _, port: _, reason: _ }
                        | SshError::Exited { host: _, command: _, status: _, said: _ }
                        | SshError::Signalled { host: _, command: _, signal: _ }
                        | SshError::Unended { host: _, command: _, reason: _ }
                        | SshError::Ssh(_),
                    )) => opened.map(|stream| (stream, v4)),
                };
                let (stream, at) = opened?;
                (Either::Right(stream), at)
            }
        };
        if let Some(path) = path {
            let request = Request::get(path.as_ref()).header(HOST, at.to_string()).body(String::new()).map_err(|source| SupervisorError::Request { call: call(), source })?;
            let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.map_err(|source| SupervisorError::Exchange { call: call(), source })?;
            let exchange = async {
                let (head, body) = sender.send_request(request).await?.into_parts();
                Ok::<_, hyper::Error>(Response::from_parts(head, body.collect().await?.to_bytes()))
            };
            let answer = match future::select(pin!(exchange), pin!(connection)).await {
                future::Either::Left((answer, _)) => answer,
                future::Either::Right((Err(closed), _)) => Err(closed),
                future::Either::Right((Ok(()), pending)) => pending.await,
            };
            let answer = answer.map_err(|source| SupervisorError::Exchange { call: call(), source })?;
            (answer.status() < StatusCode::BAD_REQUEST).ok_or_else(|| SupervisorError::Answered { call: call(), status: answer.status(), body: String::from_utf8_lossy(answer.body()).into_owned() })
        } else {
            Ok(())
        }
    }
    match ready {
        Ready::Notify => Ok(()),
        Ready::Probe { probe, within } => {
            let within = Duration::from(*within);
            let checking = || {
                let mut checking = command(on, scope, "env");
                checking.arg(format!("PATH={}", os(on).default_path()));
                checking
            };
            let call = match probe {
                Probe::Tcp(port) | Probe::Http(Http { port, path: _ }) => Call::Probe { port: *port },
                Probe::Exec(exec) => Call::Command { command: format!("{:?}", checking().args(exec.iter()).as_std()) },
            };
            let started = Instant::now();
            let ends = started + within;
            let attempt = async || match probe {
                Probe::Tcp(port) => reached(on, *port, None).await,
                Probe::Http(Http { port, path }) => reached(on, *port, Some(path)).await,
                Probe::Exec(exec) => succeeded(on, ran(on, checking().args(exec.iter()), &[]).await?).map(drop),
            };
            let stalled = || SupervisorError::Stalled { call: call.clone(), within };
            stream::try_unfold(None, async |finished: Option<SupervisorError>| {
                let trying = Instant::now();
                let failure = match time::timeout_at(ends, attempt()).await {
                    Ok(Ok(())) => None,
                    Ok(Err(failed)) => Some(failed),
                    Err(Elapsed { .. }) => Some(finished.unwrap_or_else(stalled)),
                };
                let scheduled = failure.map(|last| {
                    let now = Instant::now();
                    (last, now, (now + started.elapsed()).min(ends - now.duration_since(trying)))
                });
                match scheduled {
                    None => Ok(None),
                    Some((last, now, next)) if next <= now => Err(SupervisorError::Missed { name: name.to_owned(), within, source: Box::new(last) }),
                    Some((last, _, next)) => {
                        time::sleep_until(next).await;
                        Ok(Some(((), Some(last))))
                    }
                }
            })
            .try_collect::<()>()
            .await
        }
    }
}
