use core::{net::Ipv4Addr, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType};
use http::StatusCode;
use nonempty_collections::{NEVec, NonEmptyArrayExt};
use secrecy::{ExposeSecret, SecretString};
use zirbana_accounts::{ProviderError, aws_sdk::AccessKey};
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::{files::Upload, ports::published};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Namespace, Project};
use zirbana_registry::PinnedImage;

use crate::endpoint::Endpoint;
use crate::tenants::{Engine, Server};

// --- [MODULES] -------------------------------------------------------------------------

mod rustfs;
mod seaweedfs;

// --- [VALUES] --------------------------------------------------------------------------

pub const DATA: &str = "/data";
pub const PORT: NonZero<u16> = NonZero::new(8333).unwrap();
pub const REGION: &str = "us-east-1";

const ADMINISTRATOR: &str = "Administrator";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[expect(clippy::module_name_repetitions, reason = "`Error` alone names no source where readers import it")]
pub enum ContainerError {
    #[error(transparent)]
    Docker(Box<DockerError>),
    #[error(transparent)]
    Store(#[from] ProviderError),
}

impl From<DockerError> for ContainerError {
    fn from(source: DockerError) -> Self { Self::Docker(Box::new(source)) }
}

// --- [CONFIGURATION]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Storage {
    Durable,
    Disposable,
}

#[derive(Debug, Clone)]
pub struct ServerConfig<'login> {
    pub engine: Engine,
    pub administrator: AccessKey<'login>,
    pub former_administrator: Option<AccessKey<'login>> = None,
    pub encryption_key: &'login SecretString,
    pub storage: Storage = Storage::Durable,
    pub port: NonZero<u16> = PORT,
    pub memory: Option<NonZero<u64>> = None,
    pub stop_timeout: Duration = Duration::from_secs(10),
    pub settings: BTreeMap<String, String> = BTreeMap::new(),
}

#[derive(Debug)]
pub struct Startup {
    pub command: NEVec<String>,
    pub environment: Vec<(String, SecretString)>,
    pub uploads: Vec<Upload>,
}

impl ServerConfig<'_> {
    #[must_use]
    pub fn startup(&self) -> Startup {
        match self.engine {
            Engine::Seaweedfs => seaweedfs::startup(self),
            Engine::Rustfs => rustfs::startup(self),
        }
    }

    #[must_use]
    pub fn container(&self, project: &Project, name: &str, image: PinnedImage, published: Option<NonZero<u16>>) -> ContainerSpec {
        let Startup { command, environment, uploads } = self.startup();
        let source = match self.storage {
            Storage::Durable => Some(project.container_name(name)),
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
        let probe = Probe { check: Some(Check::Command(self.engine.healthcheck(self.port))), .. };
        let ports = published.map(|port| (self.port, Some(port)));
        ContainerSpec { probe, uploads, ..ContainerSpec::service(project, name, image, ports.as_slice(), body) }
    }
}

// --- [SERVERS]

#[derive(Debug, Clone)]
pub struct Credentials {
    pub encryption_key: SecretString,
    pub administrator: Option<(String, SecretString)>,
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
    pub async fn connected<T, E: From<DockerError>>(&self, administrator: AccessKey<'_>, timeout: Duration, work: impl AsyncFnOnce(Server) -> Result<T, E>) -> Result<T, E> {
        let port = match self.proxy {
            Some(port) => port,
            None => self.published().await?,
        };
        let connecting = async |local: NonZero<u16>| {
            let endpoint = Endpoint::compatible(&format!("http://{}:{local}", Ipv4Addr::LOCALHOST), REGION);
            work(Server::connect(self.engine, &endpoint, administrator, timeout)).await
        };
        self.docker.with_loopback(port, connecting).await
    }

    async fn published(&self) -> Result<NonZero<u16>, DockerError> {
        let container = self.docker.container(self.name).await?;
        published(container.as_slice()).into_iter().next().ok_or_else(|| self.missing("published port"))
    }

    fn missing(&self, subject: &str) -> DockerError { DockerError::Missing { subject: format!("{subject} of container {}", self.name) } }

    // --- [ADMINISTRATORS]

    pub async fn credentials(&self) -> Result<Credentials, ContainerError> {
        let (variable, administrator) = match self.engine {
            Engine::Seaweedfs => (seaweedfs::ENCRYPTION_KEY, Some(seaweedfs::administrator(self).await?)),
            Engine::Rustfs => rustfs::root_password(self).await.map(|_| (rustfs::ENCRYPTION_KEY, None))?,
        };
        let environment = self.docker.container(self.name).await?.and_then(|container| container.config?.env).unwrap_or_default();
        let encryption_key = environment.iter().find_map(|setting| setting.strip_prefix(variable)?.strip_prefix('=').filter(|value| !value.is_empty()));
        Ok(Credentials { encryption_key: encryption_key.ok_or_else(|| self.missing("encryption key"))?.into(), administrator })
    }

    pub async fn bootstrap(&self, administrator: AccessKey<'_>, timeout: Duration) -> Result<(), ContainerError> {
        match self.engine {
            Engine::Seaweedfs => Ok(()),
            Engine::Rustfs => rustfs::rotate_administrator(self, administrator, None, timeout).await,
        }
    }

    pub async fn issue_administrator(&self, former: AccessKey<'_>, next: AccessKey<'_>, timeout: Duration) -> Result<(), ContainerError> { self.administer(next, Some(former), None, timeout).await }

    pub async fn retire_administrator(&self, active: AccessKey<'_>, former: AccessKey<'_>, timeout: Duration) -> Result<(), ContainerError> {
        self.administer(active, None, Some(former), timeout).await
    }

    async fn administer(&self, active: AccessKey<'_>, beside: Option<AccessKey<'_>>, retired: Option<AccessKey<'_>>, timeout: Duration) -> Result<(), ContainerError> {
        const PAUSE: Duration = Duration::from_millis(100);
        match self.engine {
            Engine::Seaweedfs => seaweedfs::replace_administrators(self, active, beside).await?,
            Engine::Rustfs => rustfs::rotate_administrator(self, active, retired.map(|key| key.id), timeout).await?,
        }
        let settling = async {
            while !self.has_settled(active, retired, timeout).await? {
                tokio::time::sleep(PAUSE).await;
            }
            Ok(())
        };
        tokio::time::timeout(timeout, settling).await.map_err(|source| DockerError::TimedOut { subject: format!("administrators of {}", self.name), source })?
    }

    async fn has_settled(&self, active: AccessKey<'_>, retired: Option<AccessKey<'_>>, timeout: Duration) -> Result<bool, ContainerError> {
        match retired {
            Some(former) => Ok(self.accepts(active, timeout).await? && !self.accepts(former, timeout).await?),
            None => self.accepts(active, timeout).await,
        }
    }

    async fn accepts(&self, administrator: AccessKey<'_>, timeout: Duration) -> Result<bool, ContainerError> {
        let listing = async |server: Server| match server.storage().bucket_names().await {
            Ok(_) => Ok(true),
            Err(source) if matches!(source.status(), Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) => Ok(false),
            Err(source) => Err(ContainerError::from(source)),
        };
        self.connected(administrator, timeout, listing).await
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
