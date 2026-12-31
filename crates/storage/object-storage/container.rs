use core::net::{Ipv4Addr, SocketAddr};
use core::{error::Error, fmt, iter, mem::DropGuard, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType};
use bytesize::ByteSize;
use itertools::chain;
use nonempty_collections::{NEVec, NonEmptyArrayExt};
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{ProviderError, aws_sdk::AccessKey};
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

#[derive(Debug, Clone)]
pub struct ServerConfig<'key> {
    pub engine: Engine,
    pub encryption_key: &'key SecretString,
    pub volume: Option<String> = None,
    pub memory_target: Option<NonZero<u64>> = None,
    pub port: NonZero<u16> = PORT,
    pub stop_timeout: Duration = Duration::from_secs(10),
    pub settings: BTreeMap<String, String> = BTreeMap::new(),
}

impl ServerConfig<'_> {
    pub fn container(&self, project: &Project, name: &str, image: PinnedImage, published: Option<NonZero<u16>>) -> Result<ContainerSpec, ContainerError> {
        let (variable, key) = (self.engine.key_variable(), self.encryption_key.expose_secret());
        let (command, environment) = match self.engine {
            Engine::Seaweedfs => {
                let flags = self.settings("-", [
                    ("dir", &DATA),
                    ("ip", &Ipv4Addr::LOCALHOST),
                    ("ip.bind", &Ipv4Addr::UNSPECIFIED),
                    ("s3", &true),
                    ("s3.port", &self.port),
                    ("s3.config", &IDENTITIES),
                    ("master.telemetry", &false),
                    ("webdav", &false),
                    ("admin.ui", &false),
                    ("admin.port.legacy", &0),
                    ("s3.port.iceberg", &0),
                    ("s3.port.lance", &0),
                    ("mq.broker", &false),
                    ("vector", &false),
                    ("s3.autoCreateBucket", &false),
                    ("s3.allowedOrigins", &""),
                    ("s3.iam.readOnly", &false),
                    ("s3.iam.selfServiceRequiresGrant", &true),
                ])?;
                let smaller = self.volume.is_none().then(|| "-master.volumeSizeLimitMB=64".to_owned());
                let memory = self.memory_target.map(|bytes| format!("GOMEMLIMIT={bytes}"));
                (chain!(["mini".to_owned()], smaller, flags).collect::<Vec<_>>(), iter::chain([format!("{variable}={key}")], memory).collect())
            }
            Engine::Rustfs => {
                let variables = self.settings("", [
                    (variable, &key),
                    ("RUSTFS_ACCESS_KEY", &ADMINISTRATOR),
                    ("RUSTFS_SECRET_KEY_FILE", &ROOT_PASSWORD),
                    ("RUSTFS_VOLUMES", &DATA),
                    ("RUSTFS_ADDRESS", &format_args!(":{}", self.port)),
                    ("RUSTFS_CONSOLE_ENABLE", &false),
                    ("RUSTFS_CHECK_UPDATE", &false),
                    ("RUSTFS_OBS_LOG_DIRECTORY", &""),
                    ("RUSTFS_HTTP_GRACEFUL_SHUTDOWN_TIMEOUT", &(self.stop_timeout.as_secs() / 2)),
                ])?;
                (vec!["rustfs".to_owned()], variables)
            }
        };
        let volume = Mount { target: Some(DATA.to_owned()), source: self.volume.clone(), typ: Some(MountType::VOLUME), ..Mount::default() };
        let body = ContainerCreateBody {
            cmd: Some(command),
            env: Some(environment),
            stop_timeout: i64::try_from(self.stop_timeout.as_secs()).ok(),
            host_config: Some(HostConfig { init: Some(true), mounts: Some(vec![volume]), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let probe = Probe { check: Some(Check::Command(self.engine.healthcheck(self.port))), .. };
        let ports = published.map(|port| (self.port, Some(port)));
        Ok(ContainerSpec { probe, uploads: self.engine.root_login(), ..ContainerSpec::service(project, name, image, ports.as_slice(), body) })
    }

    fn settings<const COUNT: usize>(&self, prefix: &str, written: [(&str, &dyn fmt::Display); COUNT]) -> Result<Vec<String>, ContainerError> {
        let group = |name: &str| name.strip_suffix("_FILE").unwrap_or(name).to_owned();
        let taken = written.iter().map(|(name, _)| group(name)).collect::<BTreeSet<_>>();
        let conflict = self.settings.keys().find(|name| taken.contains(&group(name)));
        conflict.map_or(Ok(()), |name| Err(ContainerError::Configured(name.clone())))?;
        let own = written.iter().map(|(name, value)| format!("{prefix}{name}={value}"));
        Ok(own.chain(self.settings.iter().map(|(name, value)| format!("{prefix}{name}={value}"))).collect())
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
        let entrance = SocketAddr::from((Ipv4Addr::LOCALHOST, port.get()));
        let forward = self.docker.host().machine.forward(entrance).await.map_err(|source| ContainerError::from(DockerError::from(source)))?;
        let endpoint = Endpoint::new(&format!("http://{}", forward.address), REGION);
        let server = Server::connect(self.engine, &endpoint, AccessKey { id: ADMINISTRATOR, secret: &password, session_token: None }, timeout)
            .map_err(ContainerError::from)?
            .with_concurrency(self.docker.concurrency);
        let connected =
            self.docker.guard((server.storage().clone(), forward), "an upload that its caller left may stay in its bucket", async move |_, (storage, forward)| close(storage, forward).await);
        let result = work(server).await;
        let (storage, forward) = DropGuard::dismiss(connected);
        let closed = close(storage, forward).await;
        let value = result?;
        closed?;
        Ok(value)
    }

    pub async fn disk_space(&self) -> Result<DiskSpace, ContainerError> {
        let answer = self.docker.commands(self.name).exec(["stat", "-f", "-c", "%S %b %a", DATA]).await?;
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
        let password = self.docker.read_file(self.name, ROOT_PASSWORD).await?.filter(|password| !password.is_empty()).ok_or_else(|| self.missing("root password"))?;
        let password = String::from_utf8(password).map_err(|source| DockerError::Malformed { subject: format!("root password of container {}", self.name), source: source.into() })?;
        let container = if self.proxy.is_none() { self.docker.container(self.name).await? } else { None };
        let port = self.proxy.or_else(|| published_ports(container.as_slice()).into_iter().next()).ok_or_else(|| self.missing("published port"))?;
        Ok((port, password))
    }

    fn missing(&self, subject: &str) -> DockerError { DockerError::Missing { subject: format!("{subject} of container {}", self.name) } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn close(storage: ObjectStorage, forward: impl Send) -> Result<(), ContainerError> {
    #[cfg(feature = "transfers")]
    storage.finished().await?;
    drop((storage, forward));
    Ok(())
}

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
