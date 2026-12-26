use core::future::pending;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::{num::NonZero, time::Duration};
use std::io;

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::TryFutureExt;
use futures::future::{self, OptionFuture};
use http::{Request, StatusCode, header::HOST, uri::PathAndQuery};
use http_body_util::{BodyExt, Empty};
use hyper::{body::Bytes, client::conn::http1};
use hyper_util::rt::TokioIo;
use nonempty_collections::NEVec;
#[cfg(target_os = "linux")]
use rustix::io::Errno;
#[cfg(target_os = "linux")]
use rustix::process::{Pid, PidfdFlags, pidfd_open};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
#[cfg(target_os = "linux")]
use tokio::net::unix::pipe::Receiver;
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant};
use tokio_util::either::Either;
use zirbana_machine::{Machine, MachineError};
use zirbana_terminal::capture::Capture;

use crate::supervision::{Check, Scope};
use crate::{errors::ServiceError, service::Readiness};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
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

impl From<Elapsed> for CheckError {
    fn from(_: Elapsed) -> Self { Self::Stalled }
}

impl CheckError {
    const fn is_answer(&self) -> bool { matches!(self, Self::Answered { .. } | Self::Machine(MachineError::Command { .. })) }

    fn is_final(&self, machine: &Machine) -> bool {
        match self {
            Self::Request(_) => true,
            Self::Machine(_) if machine.is_disconnected() => true,
            Self::Machine(MachineError::Ssh(source)) => !source.is_retryable() && !source.is_resource_shortage(),
            _ => false,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn wait(machine: &Machine, scope: Scope, name: &str, readiness: &Readiness) -> Result<(), ServiceError> {
    let ended = async {
        match machine {
            Machine::Local => wait_for_main_process_exit().await,
            Machine::Ssh(_) => pending().await,
        }
    };
    wait_until_ready_or_exit(ended, machine, scope, name, readiness).await
}

pub(crate) async fn wait_until_ready_or_exit(ended: impl Future<Output = ()>, machine: &Machine, scope: Scope, name: &str, readiness: &Readiness) -> Result<(), ServiceError> {
    let Readiness::Check { check, within, .. } = readiness else { return Ok(()) };
    let within = *within;
    let answered = async {
        match check {
            Check::Tcp(port) => probe_loopback(machine, *port, None, within).await,
            Check::Http { port, path } => probe_loopback(machine, *port, Some(PathAndQuery::try_from(path.as_str()).map_err(http::Error::from)?), within).await,
            Check::Command(words) => retry(machine, within, async |left| probe_command(machine, scope, words, left).await.map_err(CheckError::from)).await,
        }
    };
    let settled = tokio::select! {
        biased;
        () = ended => Err(CheckError::ProcessEnded),
        settled = answered => settled,
    };
    settled.map_err(|source| ServiceError::NotReady { service: name.to_owned(), check: check.clone(), within, source: Box::new(source) })
}

pub(crate) async fn is_ready(machine: &Machine, scope: Scope, name: &str, readiness: &Readiness) -> Result<bool, ServiceError> {
    let asked = match readiness {
        Readiness::Check { check: Check::Command(words), within, .. } => time::timeout(*within, probe_command(machine, scope, words, *within).map_err(ServiceError::from)).await,
        Readiness::Notify { within } | Readiness::Check { within, .. } => time::timeout(probe_timeout(*within), wait_until_ready_or_exit(pending(), machine, scope, name, readiness)).await,
    };
    match asked {
        Ok(Err(lost)) if lost.is_connection_lost() => Err(lost),
        answered => Ok(matches!(answered, Ok(Ok(())))),
    }
}

fn probe_timeout(within: Duration) -> Duration { (within / 4).clamp(Duration::from_millis(250), Duration::from_secs(5)) }

async fn retry(machine: &Machine, within: Duration, attempt: impl AsyncFn(Duration) -> Result<(), CheckError>) -> Result<(), CheckError> {
    const SHORTEST: Duration = Duration::from_millis(10);
    let started = Instant::now();
    let left = || within.saturating_sub(started.elapsed());
    let mut last = CheckError::Stalled;
    let repeating = async {
        let mut pauses = ExponentialBuilder::default().with_min_delay(SHORTEST).with_max_delay(Duration::from_secs(1)).without_max_times().build();
        loop {
            match attempt(left()).await {
                Err(CheckError::Stalled) if last.is_answer() => (),
                Err(error) if !error.is_final(machine) => last = error,
                settled => break settled,
            }
            time::sleep(pauses.next().unwrap_or_default().min(left() / 2).max(SHORTEST)).await;
        }
    };
    time::timeout(within, repeating).await.unwrap_or(Err(last))
}

async fn wait_for_main_process_exit() {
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

// --- [COMMANDS]

async fn probe_command(machine: &Machine, scope: Scope, words: &NEVec<String>, left: Duration) -> Result<(), MachineError> {
    let reaper = match machine {
        Machine::Local => None,
        Machine::Ssh(_) => Some(["timeout".to_owned(), "-s".to_owned(), "KILL".to_owned(), left.as_secs().saturating_add(1).to_string()]),
    };
    let command = reaper.into_iter().flatten().chain(words.iter().cloned());
    machine.exec(command, &[], scope.into()).await.map(drop)
}

// --- [PORTS]

async fn probe_loopback(machine: &Machine, port: NonZero<u16>, path: Option<PathAndQuery>, within: Duration) -> Result<(), CheckError> {
    let longest = probe_timeout(within);
    let ask = async |address: SocketAddr| {
        let until = Instant::now() + longest;
        let stream = time::timeout_at(until, connect(machine, address)).await??;
        OptionFuture::from(path.clone().map(|path| probe_http(stream, address, path, until))).await.unwrap_or(Ok(()))
    };
    let looking = |address: IpAddr| {
        let (ask, address) = (&ask, SocketAddr::new(address, port.get()));
        Box::pin(retry(machine, within, async move |_| ask(address).await))
    };
    match future::select(looking(Ipv6Addr::LOCALHOST.into()), looking(Ipv4Addr::LOCALHOST.into())).await {
        future::Either::Left((Err(first), other)) | future::Either::Right((Err(first), other)) =>
            other.await.map_err(|last| if last.is_answer() || matches!(first, CheckError::Connect(_) | CheckError::Machine(_)) { last } else { first }),
        ready => ready.factor_first().0,
    }
}

async fn connect(machine: &Machine, address: SocketAddr) -> Result<impl AsyncRead + AsyncWrite + Unpin + use<>, CheckError> {
    match machine {
        Machine::Local => {
            let stream = Some(TcpStream::connect(address).await?).filter(|stream| stream.local_addr().ok() != Some(address));
            Ok(Either::Left(stream.ok_or_else(|| io::Error::from(io::ErrorKind::ConnectionRefused))?))
        }
        Machine::Ssh(client) => Ok(Either::Right(client.direct(address.into()).await.map_err(MachineError::from)?)),
    }
}

async fn probe_http(stream: impl AsyncRead + AsyncWrite + Unpin, address: SocketAddr, path: PathAndQuery, until: Instant) -> Result<(), CheckError> {
    let request = Request::get(path).header(HOST, address.to_string()).body(Empty::<Bytes>::new())?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
    let exchange = async {
        let mut answer = time::timeout_at(until, sender.send_request(request)).await??;
        let status = answer.status();
        let mut body = Capture::default();
        while status >= StatusCode::BAD_REQUEST
            && let Ok(Some(Ok(frame))) = time::timeout_at(until, answer.body_mut().frame()).await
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
