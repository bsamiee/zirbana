use core::net::{AddrParseError, IpAddr, Ipv4Addr};
use core::num::{NonZero, ParseIntError};
use std::io;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use base64::prelude::{BASE64_STANDARD, BASE64_URL_SAFE};
use bollard::errors::Error;
use bollard::{API_DEFAULT_VERSION, BollardRequest};
use bollard_stubs::models::{NetworkInspect, SystemInfo, SystemVersion};
use futures::channel::oneshot;
use futures::channel::oneshot::Canceled;
use futures::future;
use hyper::client::conn::http1;
use hyper::header::{HOST, HeaderValue};
use hyper::http::uri::PathAndQuery;
use hyper::{Request, Uri};
use hyper_util::rt::TokioIo;
use oci_spec::image::{Platform, PlatformBuilder};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio_util::either::Either;
use zirbana_document::Os;
use zirbana_plan::{EngineHome, Own, Subfolder, kept};
use zirbana_ssh::Connection;

use crate::DockerError;
use crate::convergence::gone;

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
    Bridge(Ipv4Addr),
    Lima,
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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn reached(socket: &Path) -> Result<Docker, DockerError> { transported(Reach::Socket(socket.into())) }

pub fn dialed(machine: &Connection) -> Result<Docker, DockerError> { transported(Reach::Machine(machine.clone())) }

pub async fn local(os: Os, home: EngineHome<'_>) -> Result<Option<Docker>, DockerError> {
    let socket = Arc::<Path>::from(endpoint(os, home));
    let reach = match os {
        Os::Macos => Reach::Guest { socket: socket.clone(), lima: kept(home, Own::In(Subfolder::Lima)).into(), limactl: kept(home, Own::Limactl).into() },
        Os::Linux => Reach::Socket(socket.clone()),
    };
    match UnixStream::connect(&socket).await {
        Ok(_) => Ok(Some(transported(reach)?)),
        Err(stopped) if matches!(stopped.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Ok(None),
        Err(source) => Err(DockerError::Unreached { socket: socket.to_path_buf(), source }),
    }
}

pub async fn opened(reach: &Reach) -> Result<(impl AsyncRead + AsyncWrite + Unpin + Send + use<>, Option<oneshot::Receiver<zirbana_ssh::SshError>>), DockerError> {
    match reach {
        Reach::Socket(socket) | Reach::Guest { socket, lima: _, limactl: _ } => {
            let stream = UnixStream::connect(socket).await.map_err(|source| DockerError::Unreached { socket: socket.to_path_buf(), source })?;
            Ok((Either::Left(stream), None))
        }
        Reach::Machine(machine) => {
            let (stream, ended) = zirbana_ssh::exec_stdio(machine, ["docker", "system", "dial-stdio"]).await?;
            Ok((Either::Right(stream), Some(ended)))
        }
    }
}

fn transported(reach: Reach) -> Result<Docker, DockerError> {
    const AUTH: &str = "X-Registry-Auth";
    let dialing = reach.clone();
    let transport = move |request: BollardRequest| {
        let dialed = dialing.clone();
        async move {
            let (mut head, body) = request.into_parts();
            head.uri = Uri::try_from(format!("/v{API_DEFAULT_VERSION}{}", head.uri.path_and_query().map_or("/", PathAndQuery::as_str)))?;
            head.headers.insert(HOST, HeaderValue::from_static(HOST_NAME));
            let auth = head.headers.get(AUTH).map(|sent| BASE64_STANDARD.decode(sent.as_bytes())).transpose()?;
            let encoded = auth.map(|bytes| HeaderValue::try_from(BASE64_URL_SAFE.encode(bytes))).transpose().map_err(http::Error::from)?;
            encoded.into_iter().for_each(|value| {
                head.headers.insert(AUTH, value);
            });
            let (stream, mut ended) = opened(&dialed).await.map_err(io::Error::other)?;
            let sent = async {
                let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
                #[cfg_attr(dylint_lib = "taraz", expect(detached_task, reason = "It ends once its sender and the body bollard reads both drop, and hyper hands its failure to that request or body"))]
                tokio::spawn(connection.with_upgrades());
                sender.send_request(Request::from_parts(head, body)).await
            };
            let sent = sent.await;
            let stated = ended.as_mut().map(oneshot::Receiver::try_recv);
            match (sent, stated) {
                (Ok(answer), _) => Ok(answer),
                (Err(hyper::Error { .. }), Some(Ok(Some(failed)))) => Err(Error::from(io::Error::other(failed))),
                (Err(failure), Some(Ok(None) | Err(Canceled)) | None) => Err(Error::from(failure)),
            }
        }
    };
    let api = bollard::Docker::connect_with_custom_transport(transport, Some(format!("http://{HOST_NAME}")), u64::MAX, API_DEFAULT_VERSION)?;
    Ok(Docker { api, reach })
}

pub async fn observe_daemon(docker: &Docker) -> Result<Daemon, DockerError> {
    let bridging = async {
        match &docker.reach {
            Reach::Guest { socket: _, lima: _, limactl: _ } => Ok(Gateway::Lima),
            Reach::Socket(_) | Reach::Machine(_) => Ok::<_, DockerError>(gateway(gone(docker.inspect_network("bridge", None).await)?)?),
        }
    };
    let (version, info, gateway) = future::join3(docker.version(), docker.info(), bridging).await;
    daemon(version?, info?, gateway?)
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
    let address = configs.filter_map(|config| config.gateway).find_map(|stated| match stated.parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => Some(Ok(address)),
        Ok(IpAddr::V6(_)) => None,
        Err(source) => Some(Err(DockerError::Gateway(source))),
    });
    Ok(Gateway::Bridge(address.transpose()?.ok_or(DockerError::Bridgeless)?))
}

pub fn daemon(version: SystemVersion, info: SystemInfo, gateway: Gateway) -> Result<Daemon, DockerError> {
    const SNAPSHOTTER: [&str; 2] = ["driver-type", "io.containerd.snapshotter.v1"];
    let (system, architecture) = version.os.zip(version.arch).ok_or(DockerError::Platformless)?;
    #[expect(clippy::expect_used, reason = "A platform builder given its operating system and architecture holds every field its build requires")]
    let platform = PlatformBuilder::default().os(system.as_str()).architecture(architecture.as_str()).build().expect("a platform of both fields");
    let store = if info.driver_status.iter().flatten().any(|pair| *pair == SNAPSHOTTER) { Store::Containerd } else { Store::Graph };
    let insecure = info.registry_config.and_then(|config| config.insecure_registry_cidrs).unwrap_or_default();
    let covers = |(block, length): (&str, &str)| match (block.parse::<Ipv4Addr>(), length.parse::<u32>()) {
        (Ok(start), Ok(prefix @ 0..=32)) => (u32::from(start) ^ u32::from(Ipv4Addr::LOCALHOST)).checked_shr(32 - prefix).is_none_or(|rest| rest == 0),
        (Ok(_), Ok(33..)) | (Err(AddrParseError { .. }), _) | (_, Err(ParseIntError { .. })) => false,
    };
    let loopback = insecure.iter().filter_map(|cidr| cidr.split_once('/')).any(covers);
    Ok(Daemon { platform, store, loopback, gateway })
}
