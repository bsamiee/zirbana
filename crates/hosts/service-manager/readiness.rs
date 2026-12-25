use core::future::pending;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::io;

use backon::{BackoffBuilder, ExponentialBuilder};
use http::header::HOST;
use http::uri::PathAndQuery;
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper::client::conn::http1;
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
            Machine::Local => process_end().await,
            Machine::Ssh(_) => pending().await,
        }
    };
    wait_unless(ended, machine, scope, name, readiness).await
}

pub(crate) async fn wait_unless(ended: impl Future<Output = ()>, machine: &Machine, scope: Scope, name: &str, readiness: &Readiness) -> Result<(), ServiceError> {
    let Readiness::Check { check, within, .. } = readiness else { return Ok(()) };
    let within = *within;
    let started = Instant::now();
    let left = || within.saturating_sub(started.elapsed());
    let look = (within / 4).clamp(Duration::from_millis(250), Duration::from_secs(5));
    let attempt = async || match check {
        Check::Tcp(port) => answer(machine, *port, None, look).await,
        Check::Http { port, path } => answer(machine, *port, Some(path.as_str()), look).await,
        Check::Command(words) => run(machine, scope, words, left().max(look)).await,
    };
    let answered = async {
        let mut pauses = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_secs(1)).without_max_times().build();
        let mut last = CheckError::Stalled;
        loop {
            match attempt().await {
                Err(CheckError::Stalled) if last.is_answer() => (),
                Err(error) if !error.is_final(machine) => last = error,
                settled => break settled,
            }
            match pauses.next().map(|pause| pause.min(left())).filter(|pause| !pause.is_zero()) {
                Some(pause) => time::sleep(pause).await,
                None => break Err(last),
            }
        }
    };
    let settled = tokio::select! {
        biased;
        () = ended => Err(CheckError::ProcessEnded),
        settled = answered => settled,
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

// --- [COMMANDS]

async fn run(machine: &Machine, scope: Scope, words: &NEVec<String>, limit: Duration) -> Result<(), CheckError> {
    let reaper = match machine {
        Machine::Local => None,
        Machine::Ssh(_) => Some(["timeout".to_owned(), "-s".to_owned(), "KILL".to_owned(), limit.as_secs().saturating_add(1).to_string()]),
    };
    let command = reaper.into_iter().flatten().chain(words.iter().cloned());
    Ok(time::timeout(limit, machine.exec(command, &[], scope.into())).await?.map(drop)?)
}

// --- [PORTS]

async fn answer(machine: &Machine, port: NonZero<u16>, path: Option<&str>, look: Duration) -> Result<(), CheckError> {
    let path = path.map(PathAndQuery::try_from).transpose().map_err(http::Error::from)?;
    let ask = async |address: IpAddr| {
        let (address, until) = (SocketAddr::new(address, port.get()), Instant::now() + look);
        let stream = time::timeout_at(until, connect(machine, address)).await??;
        match path.clone() {
            None => Ok(()),
            Some(path) => request(stream, address, path, until).await,
        }
    };
    match ask(Ipv6Addr::LOCALHOST.into()).await {
        Err(first) => ask(Ipv4Addr::LOCALHOST.into()).await.map_err(|second| if matches!(first, CheckError::Connect(_) | CheckError::Machine(_)) { second } else { first }),
        ready => ready,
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

async fn request(stream: impl AsyncRead + AsyncWrite + Unpin, address: SocketAddr, path: PathAndQuery, until: Instant) -> Result<(), CheckError> {
    let request = Request::get(path).header(HOST, address.to_string()).body(Empty::<Bytes>::new())?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
    let exchange = async {
        let mut answer = time::timeout_at(until, sender.send_request(request)).await??;
        match answer.status() {
            status if status < StatusCode::BAD_REQUEST => Ok(()),
            status => {
                let mut body = Capture::default();
                let reading = async {
                    while let Some(Ok(frame)) = answer.body_mut().frame().await {
                        frame.data_ref().into_iter().for_each(|data| body.push(data));
                    }
                };
                drop(time::timeout_at(until, reading).await);
                Err(CheckError::Answered { status, body: String::from_utf8_lossy_owned(body.finish().into()) })
            }
        }
    };
    tokio::select! {
        answered = exchange => answered,
        never = async { drop(connection.await); pending().await } => never,
    }
}
