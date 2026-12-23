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
use itertools::Itertools;
use rustix::io::Errno;
use rustix::process::{Pid, test_kill_process};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::net::TcpStream;
use tokio::time::{self, Instant};
use tokio_util::either::Either;
use tokio_util::io::StreamReader;
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh::SshError;

use crate::errors::{ServiceError, duration};
use crate::service::Scope;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    Notify { within: Duration },
    Check { check: Check, within: Duration, runner: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Check {
    #[display("port {_0}")]
    Tcp(NonZero<u16>),
    #[display("http://localhost:{port}{path}")]
    Http { port: NonZero<u16>, path: String },
    #[display("`{}`", _0.iter().format(" "))]
    Command(Vec<String>),
}

#[derive(Debug, thiserror::Error)]
pub enum CheckError {
    #[error("the service's process ended")]
    ProcessEnded,
    #[error("{check} accepts no connection")]
    Connect { check: Check, source: io::Error },
    #[error("{check} is no address HTTP can state")]
    Request { check: Check, source: http::Error },
    #[error("{check} broke off before its answer ended")]
    Exchange { check: Check, source: hyper::Error },
    #[error("{check} answered {status}: {body}")]
    Answered { check: Check, status: StatusCode, body: String },
    #[error("{check} gave no answer within {}", duration(*within))]
    Stalled { check: Check, within: Duration },
    #[error(transparent)]
    Machine(#[from] MachineError),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn wait(machine: &Machine, scope: Scope, name: &str, readiness: &Readiness) -> Result<(), ServiceError> {
    let Readiness::Check { check, within, .. } = readiness else { return Ok(()) };
    let within = *within;
    let failed = |source: CheckError| ServiceError::NotReady { service: name.to_owned(), within, source: Box::new(source) };
    let started = Instant::now();
    let process = match machine {
        Machine::Local if cfg!(target_os = "linux") => std::env::var("MAINPID").ok().and_then(|pid| pid.parse::<i32>().ok()).filter(|&pid| pid > 0).and_then(Pid::from_raw),
        _ => None,
    };
    let alive = || match process.map(test_kill_process) {
        Some(Err(Errno::SRCH)) => Err(CheckError::ProcessEnded),
        _ => Ok(()),
    };
    let ceiling = (within / 10).min(Duration::from_secs(1));
    let delays =
        ExponentialBuilder::default().with_min_delay((within / 128).clamp(Duration::from_millis(1), Duration::from_millis(50)).min(ceiling)).with_max_delay(ceiling).without_max_times().build();
    let mut last = None;
    let waited = time::timeout(within, async {
        for delay in delays {
            alive()?;
            match attempt(machine, scope, check, within.saturating_sub(started.elapsed()), (within / 8).min(Duration::from_secs(1))).await {
                Ok(()) => return Ok(()),
                Err(refused @ CheckError::Request { .. }) => return Err(refused),
                Err(broken @ CheckError::Machine(_)) if machine.is_disconnected() => return Err(broken),
                Err(error) => last = Some(error),
            }
            alive()?;
            time::sleep(delay).await;
        }
        Ok(())
    })
    .await;
    match waited {
        Ok(settled) => settled.map_err(failed),
        Err(_) => Err(failed(last.unwrap_or_else(|| CheckError::Stalled { check: check.clone(), within }))),
    }
}

async fn attempt(machine: &Machine, scope: Scope, check: &Check, remaining: Duration, diagnostic: Duration) -> Result<(), CheckError> {
    match check {
        Check::Tcp(port) => connect(machine, check, *port).await.map(drop),
        Check::Http { port, path } => {
            let (stream, address) = connect(machine, check, *port).await?;
            let request = Request::get(path).header(HOST, address.to_string()).body(Empty::<Bytes>::new()).map_err(|source| CheckError::Request { check: check.clone(), source })?;
            let exchange = |source| CheckError::Exchange { check: check.clone(), source };
            let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.map_err(exchange)?;
            let mut connection = pin!(connection);
            let (answer, live) = match future::select(pin!(sender.send_request(request)), connection.as_mut()).await {
                future::Either::Left((answer, driver)) => (answer, Some(driver)),
                future::Either::Right((Err(closed), _)) => (Err(closed), None),
                future::Either::Right((Ok(()), pending)) => (pending.await, None),
            };
            let answer = answer.map_err(exchange)?;
            let status = answer.status();
            if status < StatusCode::BAD_REQUEST {
                return Ok(());
            }
            let mut body = Vec::new();
            let reading = async {
                let mut incoming = StreamReader::new(answer.into_body().into_data_stream().map_err(io::Error::other)).take(4096);
                drop(incoming.read_to_end(&mut body).await);
            };
            let drive = async {
                match live {
                    Some(driver) => match future::select(pin!(reading), driver).await {
                        future::Either::Left(((), _)) | future::Either::Right((Err(_), _)) => (),
                        future::Either::Right((Ok(()), pending)) => pending.await,
                    },
                    None => reading.await,
                }
            };
            drop(time::timeout(diagnostic, drive).await);
            Err(CheckError::Answered { check: check.clone(), status, body: String::from_utf8_lossy_owned(body) })
        }
        Check::Command(words) => {
            let budget = remaining.max(Duration::from_nanos(1));
            let bounded = ["timeout".to_owned(), "--signal=KILL".to_owned(), "--".to_owned(), format!("{}.{:09}s", budget.as_secs(), budget.subsec_nanos())];
            let limited = bounded.into_iter().filter(|_| !matches!(machine, Machine::Local));
            Ok(machine.exec(limited.chain(words.iter().cloned()), &[], scope.into()).await.map(drop)?)
        }
    }
}

async fn connect(machine: &Machine, check: &Check, port: NonZero<u16>) -> Result<(impl AsyncRead + AsyncWrite + Unpin + use<>, SocketAddr), CheckError> {
    let [v4, v6] = [IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)].map(|address| SocketAddr::new(address, port.get()));
    match machine {
        Machine::Ssh(client) => {
            let opened = match client.direct(v4.into()).await {
                Err(error @ SshError::ChannelOpen { .. }) if !error.is_resource_shortage() => client.direct(v6.into()).await.map(|stream| (stream, v6)),
                opened => opened.map(|stream| (stream, v4)),
            };
            opened.map(|(stream, address)| (Either::Right(stream), address)).map_err(|source| MachineError::from(source).into())
        }
        Machine::Local => {
            let connected = match TcpStream::connect(v4).await {
                Ok(stream) => Ok(stream),
                Err(first) => TcpStream::connect(v6).await.map_err(|second| {
                    let unavailable = matches!(second.kind(), io::ErrorKind::AddrNotAvailable | io::ErrorKind::NetworkUnreachable | io::ErrorKind::HostUnreachable | io::ErrorKind::Unsupported)
                        || Errno::from_io_error(&second) == Some(Errno::AFNOSUPPORT);
                    if first.kind() == io::ErrorKind::ConnectionRefused && unavailable { first } else { second }
                }),
            };
            let failed = |source| CheckError::Connect { check: check.clone(), source };
            let stream = connected.map_err(failed)?;
            let address = stream.peer_addr().map_err(failed)?;
            Ok((Either::Left(stream), address))
        }
    }
}
