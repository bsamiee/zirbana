use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::io;

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::{TryStreamExt, future};
use http::header::HOST;
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use rustix::io::Errno;
use rustix::process::{Pid, test_kill_process};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::time::{self, Instant};
use tokio_util::either::Either;
use tokio_util::io::StreamReader;
use zirbana_document::host::{Os, Scope};
use zirbana_document::process::{Http, HttpPath, Probe, Ready};
use zirbana_ssh::SshError;

use crate::endpoint::{Endpoint, command, ran, succeeded};
use crate::error::{Call, SupervisorError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn wait(on: Endpoint<'_>, scope: Scope, name: &str, ready: &Ready<NonZero<u16>>) -> Result<(), SupervisorError> {
    async fn reached(on: Endpoint<'_>, port: NonZero<u16>, path: Option<&HttpPath>, diagnostic: Duration) -> Result<(), SupervisorError> {
        let call = || Call::Probe { port };
        let [v4, v6] = [IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)].map(|address| SocketAddr::new(address, port.get()));
        let (stream, at) = match on {
            Endpoint::Here(_) => {
                let connected = match TcpStream::connect(v4).await {
                    Ok(stream) => Ok(stream),
                    Err(first) => TcpStream::connect(v6).await.map_err(|second| {
                        let unavailable = matches!(
                            second.kind(),
                            io::ErrorKind::AddrNotAvailable | io::ErrorKind::NetworkUnreachable | io::ErrorKind::HostUnreachable | io::ErrorKind::Unsupported
                        ) || Errno::from_io_error(&second) == Some(Errno::AFNOSUPPORT);
                        if first.kind() == io::ErrorKind::ConnectionRefused && unavailable { first } else { second }
                    }),
                };
                let stream = connected.map_err(|source| SupervisorError::Connect { call: call(), source })?;
                let at = stream.peer_addr().map_err(|source| SupervisorError::Connect { call: call(), source })?;
                (Either::Left(stream), at)
            }
            Endpoint::Machine(machine) => {
                let opened = match machine.direct(v4.into()).await {
                    Err(error @ SshError::ChannelOpen { .. }) if !error.is_resource_shortage() => machine.direct(v6.into()).await.map(|stream| (stream, v6)),
                    opened => opened.map(|stream| (stream, v4)),
                };
                let (stream, at) = opened?;
                (Either::Right(stream), at)
            }
        };
        if let Some(path) = path {
            let request = Request::get(path.as_ref()).header(HOST, at.to_string()).body(Empty::<Bytes>::new()).map_err(|source| SupervisorError::Request { call: call(), source })?;
            let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.map_err(|source| SupervisorError::Exchange { call: call(), source })?;
            let mut connection = pin!(connection);
            let (answer, live) = match future::select(pin!(sender.send_request(request)), connection.as_mut()).await {
                future::Either::Left((answer, remaining)) => (answer, Some(remaining)),
                future::Either::Right((Err(closed), _)) => (Err(closed), None),
                future::Either::Right((Ok(()), pending)) => (pending.await, None),
            };
            let answer = answer.map_err(|source| SupervisorError::Exchange { call: call(), source })?;
            let status = answer.status();
            if status < StatusCode::BAD_REQUEST {
                Ok(())
            } else {
                let mut body = Vec::new();
                let reading = async {
                    let mut incoming = StreamReader::new(answer.into_body().into_data_stream().map_err(io::Error::other)).take(4096);
                    drop(incoming.read_to_end(&mut body).await);
                };
                let drive = async {
                    match live {
                        Some(remaining) => match future::select(pin!(reading), remaining).await {
                            future::Either::Left(((), _)) | future::Either::Right((Err(_), _)) => (),
                            future::Either::Right((Ok(()), pending)) => pending.await,
                        },
                        None => reading.await,
                    }
                };
                drop(time::timeout(diagnostic, drive).await);
                Err(SupervisorError::Answered { call: call(), status, body: String::from_utf8_lossy_owned(body) })
            }
        } else {
            Ok(())
        }
    }
    match ready {
        Ready::Notify => Ok(()),
        Ready::Probe { probe, within } => {
            let within = Duration::from(*within);
            let diagnostic = (within / 8).min(Duration::from_secs(1));
            let started = Instant::now();
            let process = match on {
                Endpoint::Here(Os::Linux) => std::env::var("MAINPID").ok().and_then(|pid| pid.parse::<i32>().ok()).filter(|&pid| pid > 0).and_then(Pid::from_raw),
                _ => None,
            };
            let alive = || match process.map(test_kill_process) {
                Some(Err(Errno::SRCH)) => Err(SupervisorError::ProcessEnded { name: name.to_owned() }),
                _ => Ok(()),
            };
            let call = match probe {
                Probe::Tcp(port) | Probe::Http(Http { port, path: _ }) => Call::Probe { port: *port },
                Probe::Exec(exec) => Call::Command { command: format!("{exec:?}") },
            };
            let attempt = async || match probe {
                Probe::Tcp(port) => reached(on, *port, None, diagnostic).await,
                Probe::Http(Http { port, path }) => reached(on, *port, Some(path), diagnostic).await,
                Probe::Exec(exec) => {
                    let invocation = match on {
                        Endpoint::Here(_) => {
                            let mut called = command(on, scope, exec.first());
                            called.args(exec.iter().skip(1));
                            called
                        }
                        Endpoint::Machine(_) => {
                            let mut called = command(on, scope, "timeout");
                            let remaining = within.saturating_sub(started.elapsed()).max(Duration::from_nanos(1));
                            let budget = format!("{}.{:09}s", remaining.as_secs(), remaining.subsec_nanos());
                            called.args(["--signal=KILL", "--", &budget]).args(exec.iter());
                            called
                        }
                    };
                    succeeded(on, ran(on, &invocation, &[]).await?).map(drop)
                }
            };
            let ceiling = (within / 10).min(Duration::from_secs(1));
            let delays = ExponentialBuilder::default()
                .with_min_delay((within / 128).clamp(Duration::from_millis(1), Duration::from_millis(50)).min(ceiling))
                .with_max_delay(ceiling)
                .without_max_times()
                .build();
            let mut last = None;
            let connection = time::timeout(within, async {
                for delay in delays {
                    alive()?;
                    match attempt().await {
                        Ok(()) => return Ok(()),
                        Err(failed @ SupervisorError::Request { .. }) => return Err(failed),
                        Err(failed @ SupervisorError::Ssh(_)) if matches!(on, Endpoint::Machine(machine) if machine.is_closed()) => return Err(failed),
                        Err(failed) => last = Some(failed),
                    }
                    alive()?;
                    time::sleep(delay).await;
                }
                Ok(())
            })
            .await;
            connection.map_err(|_| {
                let source = last.unwrap_or(SupervisorError::Stalled { call, within });
                SupervisorError::Missed { name: name.to_owned(), within, source: Box::new(source) }
            })?
        }
    }
}
