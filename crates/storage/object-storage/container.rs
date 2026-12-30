use core::{error::Error, fmt, mem::DropGuard, net::Ipv4Addr, num::NonZero, ops::ControlFlow, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount, MountType};
use bytesize::ByteSize;
use http::StatusCode;
use nonempty_collections::{NEVec, NonEmptyArrayExt};
use secrecy::{ExposeSecret, SecretString};
use serde::{Serialize, Serializer};
use serde_with::{SerializeAs, serde_as};
use tokio::{runtime::Handle, sync::oneshot, task::JoinHandle};
use zirbana_accounts::{Deadline, Pending, ProviderError, aws_sdk::AccessKey};
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::published_ports;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Namespace, Project};
use zirbana_registry::PinnedImage;

use crate::endpoint::{Endpoint, PORT, REGION};
use crate::s3::ObjectStorage;
use crate::servers::{Engine, Server};

// --- [MODULES] -------------------------------------------------------------------------

mod rustfs;
mod seaweedfs;

// --- [VALUES] --------------------------------------------------------------------------

const DATA: &str = "/data";

const ADMINISTRATOR: &str = "Administrator";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[expect(clippy::module_name_repetitions, reason = "`Error` alone names no source where readers import it")]
pub enum ContainerError {
    #[error(transparent)]
    Docker(Box<DockerError>),
    #[error(transparent)]
    Store(#[from] ProviderError),
    #[error("`{0}` is a setting the configuration of the server writes itself")]
    Configured(String),
    #[error("container {0} did not take over its administrators in time")]
    Administrators(String),
}

impl ContainerError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Docker(source) => source.kind(),
            Self::Store(source) => source.kind(),
            Self::Configured(_) => ErrorKind::InvalidInput,
            Self::Administrators(_) => ErrorKind::TimedOut,
        }
    }
}

impl From<DockerError> for ContainerError {
    fn from(source: DockerError) -> Self { Self::Docker(Box::new(source)) }
}

// --- [DISKS]

struct Bytes;

impl SerializeAs<ByteSize> for Bytes {
    fn serialize_as<S>(source: &ByteSize, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        serializer.serialize_u64(source.as_u64())
    }
}

#[serde_as]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct DiskSpace {
    #[serde(rename = "capacityBytes")]
    #[serde_as(as = "Bytes")]
    #[schemars(with = "u64")]
    pub capacity: ByteSize,
    #[serde(rename = "availableBytes")]
    #[serde_as(as = "Bytes")]
    #[schemars(with = "u64")]
    pub available: ByteSize,
}

impl fmt::Display for DiskSpace {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{} of {} free on the disk of {DATA}", self.available, self.capacity) }
}

// --- [CONFIGURATION]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Storage {
    Durable { volume: Option<String> },
    Disposable,
}

#[derive(Debug, Clone, Copy)]
pub enum Software<'login> {
    Seaweedfs { administrator: AccessKey<'login>, former: Option<AccessKey<'login>>, memory_target: Option<NonZero<u64>> },
    Rustfs,
}

impl From<Software<'_>> for Engine {
    fn from(software: Software<'_>) -> Self {
        match software {
            Software::Seaweedfs { .. } => Self::Seaweedfs,
            Software::Rustfs => Self::Rustfs,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ServerConfig<'login> {
    pub software: Software<'login>,
    pub encryption_key: &'login SecretString,
    pub storage: Storage,
    pub port: NonZero<u16> = PORT,
    pub stop_timeout: Duration = Duration::from_secs(10),
    pub settings: BTreeMap<String, String> = BTreeMap::new(),
}

struct Startup {
    command: NEVec<String>,
    environment: Vec<(String, SecretString)>,
    uploads: Vec<Upload>,
}

impl ServerConfig<'_> {
    fn startup(&self) -> Result<Startup, ContainerError> {
        match self.software {
            Software::Seaweedfs { administrator, former, memory_target } => seaweedfs::startup(self, administrator, former, memory_target),
            Software::Rustfs => rustfs::startup(self),
        }
    }

    pub fn container(&self, project: &Project, name: &str, image: PinnedImage, published: Option<NonZero<u16>>) -> Result<ContainerSpec, ContainerError> {
        let Startup { command, environment, uploads } = self.startup()?;
        let source = match &self.storage {
            Storage::Durable { volume } => volume.clone(),
            Storage::Disposable => None,
        };
        let volume = Mount { target: Some(DATA.to_owned()), source, typ: Some(MountType::VOLUME), ..Mount::default() };
        let body = ContainerCreateBody {
            cmd: Some(command.into()),
            env: Some(environment.iter().map(|(variable, value)| format!("{variable}={}", value.expose_secret())).collect()),
            stop_timeout: i64::try_from(self.stop_timeout.as_secs()).ok(),
            host_config: Some(HostConfig { init: Some(true), mounts: Some(vec![volume]), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let probe = Probe { check: Some(Check::Command(Engine::from(self.software).healthcheck(self.port))), .. };
        let ports = published.map(|port| (self.port, Some(port)));
        Ok(ContainerSpec { probe, uploads, ..ContainerSpec::service(project, name, image, ports.as_slice(), body) })
    }

    fn settings<const COUNT: usize>(&self, written: [(&'static str, String); COUNT]) -> Result<impl Iterator<Item = (&str, String)>, ContainerError> {
        let group = |name: &str| name.strip_suffix("_FILE").unwrap_or(name).to_owned();
        let taken = written.iter().map(|(name, _)| group(name)).collect::<BTreeSet<_>>();
        match self.settings.keys().find(|name| taken.contains(&group(name))) {
            Some(name) => Err(ContainerError::Configured(name.clone())),
            None => Ok(written.into_iter().chain(self.settings.iter().map(|(name, value)| (name.as_str(), value.clone())))),
        }
    }
}

// --- [SERVERS]

#[derive(Debug, Clone)]
pub struct Credentials {
    pub encryption_key: SecretString,
    pub administrator: Option<(String, SecretString)>,
}

#[derive(Debug, Clone, Copy)]
pub enum Former<'key> {
    Overlapping(AccessKey<'key>),
    Retired(AccessKey<'key>),
}

#[derive(Debug, Clone, Copy)]
pub struct Container<'server> {
    pub docker: &'server Docker,
    pub namespace: &'server Namespace,
    pub name: &'server str,
    pub engine: Engine,
    pub proxy: Option<NonZero<u16>> = None,
}

impl Container<'_> {
    pub async fn connected<T, E: From<ContainerError>>(&self, administrator: AccessKey<'_>, timeout: Duration, work: impl AsyncFnOnce(Server) -> Result<T, E>) -> Result<T, E> {
        let port = match self.proxy {
            Some(port) => port,
            None => self.published().await.map_err(ContainerError::from)?,
        };
        let ((port_sender, port_receiver), (storage_sender, storage_receiver)) = (oneshot::channel(), oneshot::channel::<ObjectStorage>());
        let docker = self.docker.clone();
        let serving = async move |local: NonZero<u16>| {
            _ = port_sender.send(local);
            if let Ok(storage) = storage_receiver.await {
                #[cfg(feature = "transfers")]
                storage.finished().await?;
                drop(storage);
            }
            Ok::<_, ContainerError>(())
        };
        let connection = tokio::spawn(async move { docker.with_loopback(port, serving).await });
        let ended = async |connection: JoinHandle<Result<(), ContainerError>>| connection.await.map_err(|stopped| ContainerError::from(DockerError::from(io::Error::from(stopped)))).flatten();
        let Ok(local) = port_receiver.await else {
            return Err(ended(connection).await.err().unwrap_or_else(|| self.missing("connection to the loopback port").into()).into());
        };

        let endpoint = Endpoint::compatible(&format!("http://{}:{local}", Ipv4Addr::LOCALHOST), REGION);
        let server = Server::connect(self.engine, &endpoint, administrator, timeout);
        let runtime = Handle::current();
        let connected = DropGuard::new((storage_sender, server.storage().clone(), connection), |(storage_sender, storage, connection)| {
            drop(storage_sender.send(storage));
            self.docker.release_later(&runtime, async move |_| drop(connection.await));
        });
        let result = work(server).await;
        let (storage_sender, storage, connection) = DropGuard::dismiss(connected);
        drop(storage_sender.send(storage));
        let closed = ended(connection).await;
        let value = result?;
        closed?;
        Ok(value)
    }

    pub async fn disk_space(&self) -> Result<DiskSpace, ContainerError> {
        let command = ["stat", "-f", "-c", "%S %b %a", DATA].map(str::to_owned).into();
        let answer = self.docker.output(self.name, ExecConfig { cmd: Some(command), ..ExecConfig::default() }).await?;
        let sizes = String::from_utf8_lossy(&answer).split_whitespace().map(str::parse::<u64>).collect::<Result<Vec<_>, _>>();
        let malformed = |source: Box<dyn Error + Send + Sync>| DockerError::Malformed { subject: format!("free space of {DATA} in container {}", self.name), source };
        match sizes.map_err(|source| malformed(source.into()))?.as_slice() {
            &[unit, blocks, available] => Ok(DiskSpace { capacity: ByteSize(blocks.saturating_mul(unit)), available: ByteSize(available.saturating_mul(unit)) }),
            _ => Err(malformed(String::from_utf8_lossy(&answer).into()).into()),
        }
    }

    async fn published(&self) -> Result<NonZero<u16>, DockerError> {
        let container = self.docker.container(self.name).await?;
        published_ports(container.as_slice()).into_iter().next().ok_or_else(|| self.missing("published port"))
    }

    async fn variable(&self, name: &str) -> Result<Option<SecretString>, DockerError> {
        let environment = self.docker.container(self.name).await?.and_then(|container| container.inspection.config?.env).unwrap_or_default();
        Ok(environment.iter().find_map(|setting| setting.strip_prefix(name)?.strip_prefix('=')).filter(|value| !value.is_empty()).map(SecretString::from))
    }

    fn missing(&self, subject: &str) -> DockerError { DockerError::Missing { subject: format!("{subject} of container {}", self.name) } }

    pub async fn credentials(&self) -> Result<Credentials, ContainerError> {
        match self.engine {
            Engine::Seaweedfs => seaweedfs::credentials(self).await,
            Engine::Rustfs => rustfs::credentials(self).await,
        }
    }

    pub async fn change_administrator(&self, active: AccessKey<'_>, former: Option<Former<'_>>, timeout: Duration) -> Result<(), ContainerError> {
        let deadline = Deadline::after(timeout);
        match self.engine {
            Engine::Seaweedfs => seaweedfs::change_administrator(self, active, former, deadline).await,
            Engine::Rustfs => rustfs::change_administrator(self, active, former, deadline).await,
        }?;
        match former {
            Some(Former::Retired(former)) => self.settled(deadline, async || Ok(!self.accepts(former, deadline).await?)).await,
            Some(Former::Overlapping(_)) | None => Ok(()),
        }
    }

    async fn settled(&self, deadline: Deadline, is_settled: impl AsyncFn() -> Result<bool, ContainerError>) -> Result<(), ContainerError> {
        const PAUSE: Duration = Duration::from_millis(100);
        let late = || ContainerError::Administrators(self.name.to_owned());
        let asking = async || Ok(if is_settled().await? { ControlFlow::Break(()) } else { ControlFlow::Continue(Pending { reason: late(), after: Some(PAUSE) }) });
        deadline.poll(asking, |last| last.unwrap_or_else(late)).await
    }

    async fn accepts(&self, administrator: AccessKey<'_>, deadline: Deadline) -> Result<bool, ContainerError> {
        let listing = async |server: Server| match server.storage().bucket_names().await {
            Ok(_) => Ok(true),
            Err(source) if matches!(source.status(), Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) => Ok(false),
            Err(source) => Err(source.into()),
        };
        self.connected(administrator, deadline.left(), listing).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Engine {
    #[must_use]
    pub fn healthcheck(self, port: NonZero<u16>) -> NEVec<String> {
        let path = match self {
            Self::Seaweedfs => "healthz",
            Self::Rustfs => "health/ready",
        };
        let address = format!("http://{}:{port}/{path}", Ipv4Addr::LOCALHOST);
        ["curl", "--fail", "--silent", "--show-error", address.as_str()].map(str::to_owned).into_nonempty_vec()
    }
}
