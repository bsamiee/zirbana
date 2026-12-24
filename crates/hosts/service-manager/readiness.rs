use core::future::pending;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::io;

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::TryStreamExt;
use http::header::HOST;
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
#[cfg(target_os = "linux")]
use rustix::io::Errno;
#[cfg(target_os = "linux")]
use rustix::process::{Pid, PidfdFlags, pidfd_open};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::net::TcpStream;
#[cfg(target_os = "linux")]
use tokio::net::unix::pipe::Receiver;
use tokio::time::{self, Instant};
use tokio_util::either::Either;
use tokio_util::io::StreamReader;
use zirbana_machine::{Machine, MachineError};
use zirbana_ssh::SshError;

use crate::errors::ServiceError;
use crate::service::Readiness;
use crate::supervision::{Check, Scope};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum CheckError {
    #[error("the service's process ended")]
    ProcessEnded,
    #[error("it accepts no connection")]
    Connect(#[from] io::Error),
    #[error("HTTP cannot state its address")]
    Request(#[from] http::Error),
    #[error("it broke off before its answer ended")]
    Exchange(#[from] hyper::Error),
    #[error("it answered {status}: {body}")]
    Answered { status: StatusCode, body: String },
    #[error("it gave no answer")]
    Stalled,
    #[error(transparent)]
    Machine(#[from] MachineError),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn wait(machine: &Machine, scope: Scope, name: &str, readiness: &Readiness) -> Result<(), ServiceError> {
    let Readiness::Check { check, within, .. } = readiness else { return Ok(()) };
    let within = *within;
    let started = Instant::now();
    let mut last = None;
    let attempts = async {
        for delay in ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_secs(1)).without_max_times().build() {
            match attempt(machine, scope, check, within.saturating_sub(started.elapsed())).await {
                Ok(()) => return Ok(()),
                Err(refused @ CheckError::Request(_)) => return Err(refused),
                Err(broken @ CheckError::Machine(_)) if machine.is_disconnected() => return Err(broken),
                Err(error) => last = Some(error),
            }
            time::sleep(delay).await;
        }
        Ok(())
    };
    let settled = tokio::select! {
        biased;
        () = process_end(), if matches!(machine, Machine::Local) => Err(CheckError::ProcessEnded),
        settled = time::timeout(within, attempts) => settled.unwrap_or_else(|_| Err(last.unwrap_or(CheckError::Stalled))),
    };
    settled.map_err(|source| ServiceError::NotReady { service: name.to_owned(), check: check.clone(), within, source: Box::new(source) })
}

async fn process_end() {
    cfg_select! {
        target_os = "linux" => {
            let main = std::env::var("MAINPID").ok().and_then(|pid| Pid::from_raw(pid.parse().ok()?));
            let watched = main.map(|pid| pidfd_open(pid, PidfdFlags::NONBLOCK).map_err(io::Error::from).and_then(Receiver::from_owned_fd_unchecked));
            match watched {
                Some(Ok(process)) => drop(process.readable().await),
                Some(Err(gone)) if Errno::from_io_error(&gone) == Some(Errno::SRCH) => (),
                Some(Err(_)) | None => pending().await,
            }
        }
        _ => pending().await,
    }
}

async fn attempt(machine: &Machine, scope: Scope, check: &Check, remaining: Duration) -> Result<(), CheckError> {
    match check {
        Check::Tcp(port) => connect(machine, *port).await.map(drop),
        Check::Http { port, path } => {
            let (stream, address) = connect(machine, *port).await?;
            let request = Request::get(path).header(HOST, address.to_string()).body(Empty::<Bytes>::new())?;
            let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
            let exchange = async {
                let answer = sender.send_request(request).await?;
                let status = answer.status();
                if status < StatusCode::BAD_REQUEST {
                    return Ok(());
                }
                let mut body = Vec::new();
                let mut incoming = StreamReader::new(answer.into_body().into_data_stream().map_err(io::Error::other)).take(4096);
                drop(time::timeout(remaining / 8, incoming.read_to_end(&mut body)).await);
                Err(CheckError::Answered { status, body: String::from_utf8_lossy_owned(body) })
            };
            tokio::select! {
                answered = exchange => answered,
                never = async { drop(connection.await); pending().await } => never,
            }
        }
        Check::Command(words) => {
            let budget = remaining.max(Duration::from_nanos(1));
            let bounded = ["timeout".to_owned(), "--signal=KILL".to_owned(), "--".to_owned(), format!("{}.{:09}s", budget.as_secs(), budget.subsec_nanos())];
            let limited = bounded.into_iter().filter(|_| !matches!(machine, Machine::Local));
            Ok(machine.exec(limited.chain(words.iter().cloned()), &[], scope.into()).await.map(drop)?)
        }
    }
}

async fn connect(machine: &Machine, port: NonZero<u16>) -> Result<(impl AsyncRead + AsyncWrite + Unpin + use<>, SocketAddr), CheckError> {
    let addresses @ [v6, v4] = [IpAddr::V6(Ipv6Addr::LOCALHOST), IpAddr::V4(Ipv4Addr::LOCALHOST)].map(|address| SocketAddr::new(address, port.get()));
    match machine {
        Machine::Local => {
            let stream = TcpStream::connect(addresses.as_slice()).await?;
            let address = stream.peer_addr()?;
            Ok((Either::Left(stream), address))
        }
        Machine::Ssh(client) => {
            let (opened, address) = match client.direct(v6.into()).await {
                Err(error @ SshError::ChannelOpen { .. }) if !error.is_resource_shortage() => (client.direct(v4.into()).await, v4),
                opened => (opened, v6),
            };
            Ok((Either::Right(opened.map_err(MachineError::from)?), address))
        }
    }
}
