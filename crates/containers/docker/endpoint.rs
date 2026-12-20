use core::fmt;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll};
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use bollard::errors::Error;
use bollard::models::{NetworkInspect, SystemInfo, SystemVersion};
use bollard::{API_DEFAULT_VERSION, BollardRequest};
use futures::future;
use http::{Method, Uri};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::Connected;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use ipnet::Ipv4Net;
use oci_spec::image::Platform;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::UnixStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::timeout;
use tokio_util::either::Either;
use tower_service::Service;
use zirbana_document::host::Os;
use zirbana_document::host::paths::{EngineHome, Location};
use zirbana_ssh::SshError;
use zirbana_ssh::connection::Connection;
use zirbana_ssh::exec::{Privilege, Process};
use zirbana_ssh::forward::Target;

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
    Lima(Arc<Path>),
    Machine(Connection),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gateway {
    Bridge(IpAddr),
    Native,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Daemon {
    pub platform: Platform,
    pub store: Store,
    pub loopback: bool,
    pub gateway: Gateway,
    pub info: SystemInfo,
    pub version: SystemVersion,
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

    pub fn connect(reach: Reach) -> Result<Self, DockerError> { transported(reach) }

    #[must_use]
    pub fn with_request_timeout(self, limit: Duration) -> Self {
        let api = self.api.with_request_modifier(move |mut request| {
            request.extensions_mut().insert(limit);
            request
        });
        Self { api, ..self }
    }
}

#[derive(Clone)]
struct Connector {
    reach: Reach,
    commands: Arc<Commands>,
}

struct Commands {
    use_fallback: AtomicBool,
    slots: Arc<Semaphore>,
}

impl Default for Commands {
    fn default() -> Self { Self { use_fallback: AtomicBool::default(), slots: Arc::new(Semaphore::new(8)) } }
}

struct CommandStream {
    process: Process,
    _permit: OwnedSemaphorePermit,
}

impl AsyncRead for CommandStream {
    fn poll_read(mut self: Pin<&mut Self>, task: &mut Context<'_>, output: &mut ReadBuf<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.process).poll_read(task, output).map_err(command_error) }
}

impl AsyncWrite for CommandStream {
    fn poll_write(mut self: Pin<&mut Self>, task: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> { Pin::new(&mut self.process).poll_write(task, bytes).map_err(command_error) }

    fn poll_flush(mut self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.process).poll_flush(task).map_err(command_error) }

    fn poll_shutdown(mut self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.process).poll_shutdown(task).map_err(command_error) }
}

fn command_error(source: io::Error) -> io::Error { source.downcast::<SshError>().map_or_else(core::convert::identity, |source| io::Error::other(ConnectError::new(source.into()))) }

#[derive(Debug)]
struct ConnectError {
    description: String,
    cause: Mutex<Option<DockerError>>,
}

impl fmt::Display for ConnectError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result { self.description.fmt(output) }
}

impl core::error::Error for ConnectError {}

impl ConnectError {
    fn new(cause: DockerError) -> Self { Self { description: cause.to_string(), cause: Mutex::new(Some(cause)) } }

    fn take(&self) -> Option<DockerError> { self.cause.lock().unwrap_or_else(PoisonError::into_inner).take() }
}

pub(crate) fn transport_error(error: &(dyn core::error::Error + 'static)) -> Option<DockerError> {
    core::iter::successors(Some(error), |cause| cause.source()).find_map(|cause| {
        let cause = cause.downcast_ref::<io::Error>().and_then(io::Error::get_ref).map_or(cause, |inner| inner);
        cause.downcast_ref::<ConnectError>().and_then(ConnectError::take)
    })
}

trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}

impl<S: AsyncRead + AsyncWrite + Send + Unpin> Duplex for S {}

impl hyper_util::client::legacy::connect::Connection for Box<dyn Duplex> {
    fn connected(&self) -> Connected { Connected::new() }
}

impl Service<Uri> for Connector {
    type Response = TokioIo<Box<dyn Duplex>>;
    type Error = ConnectError;
    type Future = future::BoxFuture<'static, Result<Self::Response, Self::Error>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), ConnectError>> { Poll::Ready(Ok(())) }

    fn call(&mut self, _: Uri) -> Self::Future {
        let connector = self.clone();
        Box::pin(async move {
            let stream: Box<dyn Duplex> = Box::new(open(&connector.reach, &connector.commands).await.map_err(ConnectError::new)?);
            Ok(TokioIo::new(stream))
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn reached(socket: &Path) -> Result<Docker, DockerError> { Docker::connect(Reach::Socket(socket.into())) }

pub fn dialed(machine: &Connection) -> Result<Docker, DockerError> { Docker::connect(Reach::Machine(machine.clone())) }

pub fn configured(os: Os, home: EngineHome<'_>) -> Result<Option<PathBuf>, DockerError> {
    let host = bollard::context::resolve_host("")?;
    let configured = Path::new(host.strip_prefix("unix://").unwrap_or(&host));
    let socket = |path: &Path| match fs_err::metadata(path) {
        Ok(file) => Ok(file.file_type().is_socket().then(|| path.to_owned())),
        Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(DockerError::from(source)),
    };
    match (host.as_str(), os, home) {
        ("", Os::Macos, EngineHome::User(path)) if !fs_err::exists(home.path(Location::Guest))? =>
            socket(&path.join(".docker/run/docker.sock"))?.map_or_else(|| socket(Path::new(SOCKET)), |path| Ok(Some(path))),
        ("", Os::Linux, EngineHome::User(_)) => {
            let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|path| path.is_absolute());
            let uid = rustix::process::getuid().as_raw();
            socket(&runtime.unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}"))).join("docker.sock"))
        }
        ("", _, _) => Ok(None),
        (_, _, _) if configured.is_absolute() => Ok(Some(configured.to_owned())),
        (_, _, _) => Err(DockerError::UnsupportedEndpoint { host }),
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
    let explicit = configured(os, home)?;
    let managed = explicit.is_none() && os == Os::Macos;
    let socket = explicit.unwrap_or_else(|| endpoint(os, home));
    match UnixStream::connect(&socket).await {
        Ok(_) => Docker::connect(if managed { Reach::Lima(socket.into()) } else { Reach::Socket(socket.into()) }).map(Some),
        Err(stopped) if matches!(stopped.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Ok(None),
        Err(source) => Err(DockerError::Unreached { socket, source }),
    }
}

pub async fn opened(reach: &Reach) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, DockerError> { open(reach, &Commands::default()).await }

async fn open(reach: &Reach, commands: &Commands) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, DockerError> {
    match reach {
        Reach::Socket(socket) | Reach::Lima(socket) => {
            let stream = UnixStream::connect(socket).await.map_err(|source| DockerError::Unreached { socket: socket.to_path_buf(), source })?;
            Ok(Either::Left(stream))
        }
        Reach::Machine(machine) => {
            let process = async || {
                let permit = commands.slots.clone().acquire_owned().await.map_err(io::Error::other)?;
                let process = machine.process(["docker", "system", "dial-stdio"], Privilege::Login).await?.checked_eof();
                Ok::<_, DockerError>(Either::Right(Either::Right(CommandStream { process, _permit: permit })))
            };
            if commands.use_fallback.load(Ordering::Relaxed) {
                process().await
            } else {
                match machine.direct(Target::Unix(PathBuf::from(SOCKET))).await {
                    Ok(stream) => Ok(Either::Right(Either::Left(stream))),
                    Err(source @ SshError::ChannelOpen { .. }) if !source.is_resource_shortage() => {
                        let stream = process().await?;
                        commands.use_fallback.store(true, Ordering::Relaxed);
                        Ok(stream)
                    }
                    Err(source) => Err(source.into()),
                }
            }
        }
    }
}

fn transported(reach: Reach) -> Result<Docker, DockerError> {
    let client = Client::builder(TokioExecutor::new()).pool_timer(TokioTimer::new()).pool_max_idle_per_host(0).build(Connector { reach: reach.clone(), commands: Arc::default() });
    let transport = move |request: BollardRequest| {
        let client = client.clone();
        async move {
            let uri = request.uri().clone();
            let limit = request.extensions().get::<Duration>().copied().or_else(|| {
                let last = uri.path().rsplit('/').next();
                let upload = request.method() == Method::PUT && last == Some("archive");
                (!upload && !matches!(last, Some("wait" | "events" | "stop" | "load" | "build"))).then_some(Duration::from_mins(2))
            });
            let response = match limit {
                Some(limit) => timeout(limit, client.request(request)).await.map_err(|source| io::Error::other(DockerError::TimedOut { subject: uri.path().to_owned(), source }))?,
                None => client.request(request).await,
            };
            response.map_err(|error| {
                let carried = transport_error(&error);
                Error::from(carried.map_or_else(|| io::Error::other(error), io::Error::other))
            })
        }
    };
    let api = bollard::Docker::connect_with_custom_transport(transport, Some(format!("http://{HOST_NAME}")), u64::MAX, API_DEFAULT_VERSION)?;
    Ok(Docker { api, reach })
}

pub async fn observe_daemon(docker: &Docker) -> Result<Daemon, DockerError> {
    let bridging = async {
        match &docker.reach {
            Reach::Lima(_) => Ok(Gateway::Native),
            Reach::Socket(_) | Reach::Machine(_) => Ok::<_, DockerError>(gateway(gone(docker.inspect_network("bridge", None).await)?)?),
        }
    };
    let (version, surveyed, bridge) = future::join3(docker.version(), docker.info(), bridging).await;
    let info = surveyed?;
    let gateway = if matches!(info.operating_system.as_deref(), Some("Docker Desktop" | "OrbStack")) { Gateway::Native } else { bridge? };
    daemon(version?, info, gateway)
}

#[must_use]
pub fn endpoint(os: Os, home: EngineHome<'_>) -> PathBuf {
    match os {
        Os::Macos => home.path(Location::Guest).join(FORWARDED),
        Os::Linux => PathBuf::from(SOCKET),
    }
}

#[must_use]
pub fn allocated(status: u16, message: &str) -> Option<NonZero<u16>> {
    (status == 500).then_some(())?;
    let legacy = message
        .strip_suffix(" failed: port is already allocated")
        .and_then(|bound| bound.rsplit_once("Bind for "))
        .and_then(|(_, address)| address.rsplit_once(':'))
        .and_then(|(_, digits)| digits.parse().ok());
    legacy.or_else(|| {
        message.contains("address already in use").then_some(())?;
        let (_, binding) = message.split_once("failed to bind host port for ")?;
        let digits = match binding.split_once("]:") {
            Some((_, port)) if binding.starts_with('[') => port,
            _ => binding.split_once(':')?.1,
        };
        digits.split(|character: char| !character.is_ascii_digit()).next()?.parse().ok()
    })
}

#[must_use]
pub fn outdated(status: u16, message: &str) -> bool { status == 400 && message.strip_prefix("client version ").is_some_and(|rest| rest.contains(" is too new")) }

fn gateway(bridge: Option<NetworkInspect>) -> Result<Gateway, DockerError> {
    let configs = bridge.and_then(|network| network.ipam?.config).into_iter().flatten();
    let addresses = configs.filter_map(|config| config.gateway).filter(|stated| !stated.is_empty()).map(|stated| stated.parse::<IpAddr>().map_err(DockerError::Gateway)).collect::<Result<Vec<_>, _>>()?;
    Ok(addresses.into_iter().min_by_key(IpAddr::is_ipv6).map_or(Gateway::Native, Gateway::Bridge))
}

fn daemon(version: SystemVersion, info: SystemInfo, gateway: Gateway) -> Result<Daemon, DockerError> {
    const SNAPSHOTTER: [&str; 2] = ["driver-type", "io.containerd.snapshotter.v1"];
    let (system, architecture) = version.os.as_deref().zip(version.arch.as_deref())
        .filter(|(os, arch)| !os.is_empty() && !arch.is_empty()).ok_or(DockerError::Platformless)?;
    let mut platform = Platform::default();
    platform.set_os(system.into()).set_architecture(architecture.into());
    let store = if info.driver_status.iter().flatten().any(|pair| *pair == SNAPSHOTTER) { Store::Containerd } else { Store::Graph };
    let insecure = info.registry_config.as_ref().and_then(|config| config.insecure_registry_cidrs.as_deref()).unwrap_or_default();
    let loopback = insecure.iter().filter_map(|cidr| cidr.parse::<Ipv4Net>().ok()).any(|network| network.contains(&Ipv4Addr::LOCALHOST));
    Ok(Daemon { platform, store, loopback, gateway, info, version })
}
