use core::net::{IpAddr, Ipv4Addr};
use core::num::{NonZero, ParseIntError};
use core::pin::Pin;
use core::task::{Context, Poll, ready};
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bollard::errors::Error;
use bollard::models::{NetworkInspect, SystemInfo, SystemVersion};
use bollard::{API_DEFAULT_VERSION, BollardRequest};
use futures::channel::oneshot::Receiver;
use futures::future;
use hyper::client::conn::http1;
use hyper::header::{HOST, HeaderValue};
use hyper::{Request, Uri};
use hyper_util::rt::TokioIo;
use ipnet::Ipv4Net;
use oci_spec::image::{Platform, PlatformBuilder};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::UnixStream;
use tokio_util::either::Either;
use tokio_util::task::AbortOnDropHandle;
use zirbana_document::host::Os;
use zirbana_plan::folder::{EngineHome, Own, Subfolder, kept};
use zirbana_ssh::connection::Connection;
use zirbana_ssh::error::SshError;

use crate::error::DockerError;
use crate::rollout::gone;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Store {
    Containerd,
    Graph,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const HOST_NAME: &str = "api.moby.localhost";

pub(crate) const SOCKET: &str = "/var/run/docker.sock";

pub(crate) const FORWARDED: &str = "sock/docker.sock";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Reach {
    Socket(Arc<Path>),
    Guest { socket: Arc<Path>, lima: Arc<Path>, limactl: Arc<Path> },
    Machine(Connection),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gateway {
    Bridge(IpAddr),
    Native,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Daemon {
    pub platform: Platform,
    pub store: Store,
    pub loopback: bool,
    pub gateway: Gateway,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Deref)]
pub struct Docker {
    #[deref]
    api: bollard::Docker,
    reach: Reach,
}

impl Docker {
    #[must_use]
    pub const fn reach(&self) -> &Reach { &self.reach }

    #[must_use]
    pub fn with_request_timeout(self, timeout: Duration) -> Self { Self { api: self.api.with_timeout(timeout), ..self } }
}

struct Dial<S> {
    stream: S,
    ended: Option<Receiver<Result<(), SshError>>>,
    input_closed: bool,
    output_closed: bool,
    shutdown_error: Option<io::Error>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for Dial<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if buffer.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        if !self.output_closed {
            let before = buffer.filled().len();
            ready!(Pin::new(&mut self.stream).poll_read(cx, buffer))?;
            if buffer.filled().len() != before {
                return Poll::Ready(Ok(()));
            }
            self.output_closed = true;
        }
        if !self.input_closed {
            self.shutdown_error = ready!(self.as_mut().poll_shutdown(cx)).err();
            self.input_closed = true;
        }
        let Some(ended) = self.ended.as_mut() else { return Poll::Ready(Ok(())) };
        let status = ready!(Pin::new(ended).poll(cx));
        self.ended = None;
        Poll::Ready(match status {
            Ok(outcome) => outcome.map_err(io::Error::other).and(self.shutdown_error.take().map_or(Ok(()), Err)),
            Err(canceled) => Err(io::Error::new(ErrorKind::ConnectionAborted, canceled)),
        })
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Dial<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        if self.input_closed { Poll::Ready(Err(ErrorKind::BrokenPipe.into())) } else { Pin::new(&mut self.stream).poll_write(cx, bytes) }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.stream).poll_flush(cx) }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if !self.input_closed {
            ready!(Pin::new(&mut self.stream).poll_shutdown(cx))?;
            self.input_closed = true;
        }
        Poll::Ready(Ok(()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn reached(socket: &Path) -> Result<Docker, DockerError> { transported(Reach::Socket(socket.into())) }

pub fn dialed(machine: &Connection) -> Result<Docker, DockerError> { transported(Reach::Machine(machine.clone())) }

pub fn configured(os: Os, home: EngineHome<'_>) -> Result<Option<PathBuf>, DockerError> {
    let host = bollard::context::resolve_host("")?;
    let path = Path::new(host.strip_prefix("unix://").unwrap_or(&host));
    match host.as_str() {
        "" if os == Os::Macos && !fs_err::exists(kept(home, Own::Guest))? => match fs_err::metadata(SOCKET) {
            Ok(file) => Ok(file.file_type().is_socket().then(|| PathBuf::from(SOCKET))),
            Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(None),
            Err(source) => Err(source.into()),
        },
        "" => Ok(None),
        _ if path.is_absolute() => Ok(Some(path.to_owned())),
        _ => Err(io::Error::new(ErrorKind::Unsupported, "local Docker requires a Unix socket. Select a unix:// Docker host or context").into()),
    }
}

#[must_use]
pub fn stopped(os: Os, home: EngineHome<'_>) -> DockerError {
    match configured(os, home) {
        Ok(socket) => DockerError::Stopped { socket: socket.unwrap_or_else(|| endpoint(os, home)) },
        Err(error) => error,
    }
}

pub async fn local(os: Os, home: EngineHome<'_>) -> Result<Option<Docker>, DockerError> {
    let selected = configured(os, home)?;
    let guest = os == Os::Macos && selected.is_none();
    let socket = Arc::<Path>::from(selected.unwrap_or_else(|| endpoint(os, home)));
    match UnixStream::connect(&socket).await {
        Ok(_) if guest => transported(Reach::Guest { socket, lima: kept(home, Own::In(Subfolder::Lima)).into(), limactl: kept(home, Own::Limactl).into() }).map(Some),
        Ok(_) => transported(Reach::Socket(socket)).map(Some),
        Err(stopped) if matches!(stopped.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Ok(None),
        Err(source) => Err(DockerError::Unreached { socket: socket.to_path_buf(), source }),
    }
}

pub async fn opened(reach: &Reach) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, DockerError> {
    match reach {
        Reach::Socket(socket) | Reach::Guest { socket, lima: _, limactl: _ } => {
            let stream = UnixStream::connect(socket).await.map_err(|source| DockerError::Unreached { socket: socket.to_path_buf(), source })?;
            Ok(Either::Left(stream))
        }
        Reach::Machine(machine) => {
            let (stream, ended) = machine.exec_stdio(["docker", "system", "dial-stdio"]).await?;
            Ok(Either::Right(Dial { stream, ended: Some(ended), input_closed: false, output_closed: false, shutdown_error: None }))
        }
    }
}

fn transported(reach: Reach) -> Result<Docker, DockerError> {
    let dialing = reach.clone();
    let transport = move |request: BollardRequest| {
        let dialed = dialing.clone();
        async move {
            let (mut head, body) = request.into_parts();
            head.uri = head.uri.into_parts().path_and_query.map_or_else(|| Uri::from_static("/"), Uri::from);
            head.headers.insert(HOST, HeaderValue::from_static(HOST_NAME));
            let stream = opened(&dialed).await.map_err(io::Error::other)?;
            let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
            let driver = AbortOnDropHandle::new(tokio::spawn(connection.with_upgrades()));
            let response = sender.send_request(Request::from_parts(head, body)).await?;
            drop(driver.detach());
            Ok::<_, Error>(response)
        }
    };
    let api = bollard::Docker::connect_with_custom_transport(transport, Some(format!("http://{HOST_NAME}")), u64::MAX, API_DEFAULT_VERSION)?;
    Ok(Docker { api, reach })
}

pub async fn observe_daemon(docker: &Docker) -> Result<Daemon, DockerError> {
    let bridging = async {
        match &docker.reach {
            Reach::Guest { socket: _, lima: _, limactl: _ } => Ok(Gateway::Native),
            Reach::Socket(_) | Reach::Machine(_) => Ok::<_, DockerError>(gateway(gone(docker.inspect_network("bridge", None).await)?)?),
        }
    };
    let (version, surveyed, bridge) = future::join3(docker.version(), docker.info(), bridging).await;
    let info = surveyed?;
    let gateway = if info.operating_system.as_deref() == Some("Docker Desktop") { Gateway::Native } else { bridge? };
    daemon(version?, info, gateway)
}

#[must_use]
pub fn endpoint(os: Os, home: EngineHome<'_>) -> PathBuf {
    match os {
        Os::Macos => kept(home, Own::Guest).join(FORWARDED),
        Os::Linux => PathBuf::from(SOCKET),
    }
}

#[must_use]
pub fn allocated(status: u16, message: &str) -> Option<NonZero<u16>> {
    let bound = message.strip_suffix(" failed: port is already allocated")?;
    let (_, address) = bound.rsplit_once("Bind for ")?;
    let (_, digits) = address.rsplit_once(':')?;
    match (status, digits.parse::<NonZero<u16>>()) {
        (500, Ok(port)) => Some(port),
        (_, Ok(_) | Err(ParseIntError { .. })) => None,
    }
}

#[must_use]
pub fn outdated(status: u16, message: &str) -> bool { status == 400 && message.strip_prefix("client version ").is_some_and(|rest| rest.contains(" is too new")) }

pub fn gateway(bridge: Option<NetworkInspect>) -> Result<Gateway, DockerError> {
    let configs = bridge.and_then(|network| network.ipam?.config).into_iter().flatten();
    let addresses = configs.filter_map(|config| config.gateway).map(|stated| stated.parse::<IpAddr>().map_err(DockerError::Gateway)).collect::<Result<Vec<_>, _>>()?;
    Ok(addresses.into_iter().min_by_key(IpAddr::is_ipv6).map_or(Gateway::Native, Gateway::Bridge))
}

pub fn daemon(version: SystemVersion, info: SystemInfo, gateway: Gateway) -> Result<Daemon, DockerError> {
    const SNAPSHOTTER: [&str; 2] = ["driver-type", "io.containerd.snapshotter.v1"];
    let (system, architecture) = version.os.zip(version.arch).ok_or(DockerError::Platformless)?;
    #[expect(clippy::expect_used, reason = "A platform builder given its operating system and architecture holds every field its build requires")]
    let platform = PlatformBuilder::default().os(system.as_str()).architecture(architecture.as_str()).build().expect("a platform of both fields");
    let store = if info.driver_status.iter().flatten().any(|pair| *pair == SNAPSHOTTER) { Store::Containerd } else { Store::Graph };
    let insecure = info.registry_config.and_then(|config| config.insecure_registry_cidrs).unwrap_or_default();
    let loopback = insecure.iter().filter_map(|cidr| cidr.parse::<Ipv4Net>().ok()).any(|network| network.contains(&Ipv4Addr::LOCALHOST));
    Ok(Daemon { platform, store, loopback, gateway })
}
