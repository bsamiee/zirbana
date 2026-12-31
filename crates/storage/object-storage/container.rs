use core::{error::Error, fmt, iter, mem::DropGuard, net::Ipv4Addr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount, MountType};
use bytesize::ByteSize;
use nonempty_collections::{NEVec, NonEmptyArrayExt};
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use serde_json::json;
use tokio::{runtime::Handle, sync::oneshot, task::JoinHandle};
use uuid::Uuid;
use zirbana_accounts::{ProviderError, aws_sdk::AccessKey};
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::{FileOwner, Upload, UploadChange};
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::published_ports;
use zirbana_docker::{ContainerSpec, DockerError, Project, ProjectClient};
use zirbana_registry::PinnedImage;

use crate::endpoint::{Endpoint, PORT, REGION};
use crate::s3::ObjectStorage;
use crate::servers::{Engine, Server};

// --- [VALUES] --------------------------------------------------------------------------

const ADMINISTRATOR: &str = "Administrator";

const DATA: &str = "/data";

const IDENTITIES: &str = "/etc/seaweedfs/identities.json";

const ROOT_PASSWORD: &str = "/etc/root-password";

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
}

impl ContainerError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Docker(source) => source.kind(),
            Self::Store(source) => source.kind(),
            Self::Configured(_) => ErrorKind::InvalidInput,
        }
    }
}

impl From<DockerError> for ContainerError {
    fn from(source: DockerError) -> Self { Self::Docker(Box::new(source)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct DiskSpace {
    #[serde(rename = "capacityBytes")]
    pub capacity: u64,
    #[serde(rename = "availableBytes")]
    pub available: u64,
}

impl fmt::Display for DiskSpace {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{} of {} free on the disk of {DATA}", ByteSize(self.available), ByteSize(self.capacity)) }
}

// --- [CONFIGURATION]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Storage {
    Durable { volume: Option<String> },
    Disposable,
}

#[derive(Debug, Clone)]
pub struct ServerConfig<'key> {
    pub engine: Engine,
    pub encryption_key: &'key SecretString,
    pub storage: Storage,
    pub memory_target: Option<NonZero<u64>> = None,
    pub port: NonZero<u16> = PORT,
    pub stop_timeout: Duration = Duration::from_secs(10),
    pub settings: BTreeMap<String, String> = BTreeMap::new(),
}

impl ServerConfig<'_> {
    pub fn container(&self, project: &Project, name: &str, image: PinnedImage, published: Option<NonZero<u16>>) -> Result<ContainerSpec, ContainerError> {
        let key = self.encryption_key.expose_secret().to_owned();
        let (command, environment) = match self.engine {
            Engine::Seaweedfs => {
                let flags = self.settings([
                    ("dir", DATA.to_owned()),
                    ("ip", Ipv4Addr::LOCALHOST.to_string()),
                    ("ip.bind", Ipv4Addr::UNSPECIFIED.to_string()),
                    ("s3", true.to_string()),
                    ("s3.port", self.port.to_string()),
                    ("s3.config", IDENTITIES.to_owned()),
                    ("master.telemetry", false.to_string()),
                    ("webdav", false.to_string()),
                    ("admin.ui", false.to_string()),
                    ("admin.port.legacy", "0".to_owned()),
                    ("s3.port.iceberg", "0".to_owned()),
                    ("s3.port.lance", "0".to_owned()),
                    ("mq.broker", false.to_string()),
                    ("vector", false.to_string()),
                    ("s3.autoCreateBucket", false.to_string()),
                    ("s3.allowedOrigins", String::new()),
                    ("s3.iam.readOnly", false.to_string()),
                    ("s3.iam.selfServiceRequiresGrant", true.to_string()),
                ])?;
                let volumes = matches!(self.storage, Storage::Disposable).then(|| ("master.volumeSizeLimitMB", "64".to_owned()));
                let flags = volumes.into_iter().chain(flags).map(|(name, value)| format!("-{name}={value}"));
                let memory = self.memory_target.map(|bytes| ("GOMEMLIMIT", bytes.to_string()));
                (iter::chain(["mini".to_owned()], flags).collect::<Vec<_>>(), iter::chain([(self.engine.key_variable(), key)], memory).collect::<Vec<_>>())
            }
            Engine::Rustfs => {
                let variables = self.settings([
                    (self.engine.key_variable(), key),
                    ("RUSTFS_ACCESS_KEY", ADMINISTRATOR.to_owned()),
                    ("RUSTFS_SECRET_KEY_FILE", ROOT_PASSWORD.to_owned()),
                    ("RUSTFS_VOLUMES", DATA.to_owned()),
                    ("RUSTFS_ADDRESS", format!(":{}", self.port)),
                    ("RUSTFS_CONSOLE_ENABLE", false.to_string()),
                    ("RUSTFS_CHECK_UPDATE", false.to_string()),
                    ("RUSTFS_OBS_LOG_DIRECTORY", String::new()),
                    ("RUSTFS_HTTP_GRACEFUL_SHUTDOWN_TIMEOUT", (self.stop_timeout.as_secs() / 2).to_string()),
                ])?;
                (vec!["rustfs".to_owned()], variables.collect())
            }
        };
        let source = match &self.storage {
            Storage::Durable { volume } => volume.clone(),
            Storage::Disposable => None,
        };
        let volume = Mount { target: Some(DATA.to_owned()), source, typ: Some(MountType::VOLUME), ..Mount::default() };
        let body = ContainerCreateBody {
            cmd: Some(command),
            env: Some(environment.into_iter().map(|(variable, value)| format!("{variable}={value}")).collect()),
            stop_timeout: i64::try_from(self.stop_timeout.as_secs()).ok(),
            host_config: Some(HostConfig { init: Some(true), mounts: Some(vec![volume]), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let probe = Probe { check: Some(Check::Command(self.engine.healthcheck(self.port))), .. };
        let ports = published.map(|port| (self.port, Some(port)));
        Ok(ContainerSpec { probe, uploads: self.engine.root_login(), ..ContainerSpec::service(project, name, image, ports.as_slice(), body) })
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

#[derive(Debug, Clone, Copy)]
pub struct Container<'server> {
    pub docker: &'server ProjectClient,
    pub name: &'server str,
    pub engine: Engine,
    pub proxy: Option<NonZero<u16>> = None,
}

impl Container<'_> {
    pub async fn with_server<T, E: From<ContainerError>>(&self, timeout: Duration, work: impl AsyncFnOnce(Server) -> Result<T, E>) -> Result<T, E> {
        let (port, password) = self.entrance().await.map_err(ContainerError::from)?;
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

        let endpoint = Endpoint::new(&format!("http://{}:{local}", Ipv4Addr::LOCALHOST), REGION);
        let server = Server::connect(self.engine, &endpoint, AccessKey { id: ADMINISTRATOR, secret: &password, session_token: None }, timeout);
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
            &[unit, blocks, available] => Ok(DiskSpace { capacity: blocks.saturating_mul(unit), available: available.saturating_mul(unit) }),
            _ => Err(malformed(String::from_utf8_lossy(&answer).into()).into()),
        }
    }

    pub async fn encryption_key(&self) -> Result<SecretString, ContainerError> {
        let environment = self.docker.container(self.name).await?.and_then(|container| container.inspection.config?.env).unwrap_or_default();
        let key = environment.iter().find_map(|setting| setting.strip_prefix(self.engine.key_variable())?.strip_prefix('=')).filter(|key| !key.is_empty());
        Ok(key.map(SecretString::from).ok_or_else(|| self.missing("encryption key"))?)
    }

    async fn entrance(&self) -> Result<(NonZero<u16>, String), DockerError> {
        let password = self.docker.read_file(self.name, ROOT_PASSWORD, Limits { .. }).await?.filter(|password| !password.is_empty()).ok_or_else(|| self.missing("root password"))?;
        let password = String::from_utf8(password).map_err(|source| DockerError::Malformed { subject: format!("root password of container {}", self.name), source: source.into() })?;
        let container = if self.proxy.is_none() { self.docker.container(self.name).await? } else { None };
        let port = self.proxy.or_else(|| published_ports(container.as_slice()).into_iter().next()).ok_or_else(|| self.missing("published port"))?;
        Ok((port, password))
    }

    fn missing(&self, subject: &str) -> DockerError { DockerError::Missing { subject: format!("{subject} of container {}", self.name) } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Engine {
    const fn key_variable(self) -> &'static str {
        match self {
            Self::Seaweedfs => "WEED_S3_SSE_KEY",
            Self::Rustfs => "RUSTFS_SSE_S3_MASTER_KEY",
        }
    }

    fn root_login(self) -> Vec<Upload> {
        let password = Uuid::new_v4().simple().to_string();
        let file = |path: &str, user, contents: String| Upload { path: path.to_owned(), owner: FileOwner::Ids(user, 0), bytes: contents.into_bytes().into(), on_change: UploadChange::Keep, .. };
        match self {
            Self::Seaweedfs => {
                let root = json!({ "name": "root", "actions": ["Admin"], "credentials": [{ "accessKey": ADMINISTRATOR, "secretKey": password }] });
                vec![file(IDENTITIES, 1_000, json!({ "identities": [root] }).to_string()), file(ROOT_PASSWORD, 1_000, password)]
            }
            Self::Rustfs => vec![file(ROOT_PASSWORD, 10_001, password)],
        }
    }

    pub fn healthcheck(self, port: NonZero<u16>) -> NEVec<String> {
        let path = match self {
            Self::Seaweedfs => "healthz",
            Self::Rustfs => "health/ready",
        };
        let address = format!("http://{}:{port}/{path}", Ipv4Addr::LOCALHOST);
        ["curl", "--fail", "--silent", "--show-error", address.as_str()].map(str::to_owned).into_nonempty_vec()
    }
}
