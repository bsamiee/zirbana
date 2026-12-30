use core::time::Duration;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio_util::task::task_tracker::TaskTrackerToken;
#[cfg(feature = "ssh")]
use zirbana_machine::Machine;
#[cfg(feature = "ssh")]
use zirbana_machine::docker::{GROUP, Installation, RELEASE};

use crate::client::Docker;
use crate::errors::DockerError;

// --- [VALUES] --------------------------------------------------------------------------

pub const SYSTEM_SOCKET: &str = "/var/run/docker.sock";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Host {
    Socket(Arc<Path>),
    VirtualMachine(Arc<Path>),
    #[cfg(feature = "ssh")]
    Ssh(zirbana_ssh::Client),
}

impl Host {
    #[must_use]
    pub fn socket(path: &Path) -> Self { Self::Socket(path.into()) }

    #[must_use]
    pub fn local_socket(&self) -> Option<&Path> {
        match self {
            Self::Socket(path) | Self::VirtualMachine(path) => Some(path),
            #[cfg(feature = "ssh")]
            Self::Ssh(_) => None,
        }
    }

    #[must_use]
    pub fn engine_socket(&self) -> &Path {
        match self {
            Self::Socket(path) if cfg!(target_os = "linux") => path,
            _ => Path::new(SYSTEM_SOCKET),
        }
    }

    pub(super) fn background_task(&self) -> Option<TaskTrackerToken> {
        match self {
            Self::Socket(_) | Self::VirtualMachine(_) => None,
            #[cfg(feature = "ssh")]
            Self::Ssh(client) => Some(client.background_task()),
        }
    }

    pub async fn answer(self, within: Duration) -> Result<Docker, DockerError> {
        let docker = Docker::connect(self)?;
        docker.answers(within).await.map(|()| docker)
    }

    #[cfg(feature = "ssh")]
    pub async fn prepare(client: zirbana_ssh::Client, receipt: &Path, within: Duration) -> Result<zirbana_ssh::Client, DockerError> {
        let answering = async |release: Option<&_>| {
            let machine = Machine::from(client.clone());
            let installation = Installation::observe(&machine, GROUP).await?;
            let release = release.or(installation.release.as_ref()).unwrap_or(&RELEASE).clone();
            let machine = installation.prepare(machine, &release, receipt, within).await?;
            let client = machine.client().unwrap_or(&client).clone();
            Docker::connect(Self::Ssh(client.clone()))?.daemon().await.map(|_| client)
        };
        match answering(None).await {
            Err(DockerError::Outdated { .. }) => answering(Some(&RELEASE)).await,
            settled => settled,
        }
    }
}

#[cfg(feature = "ssh")]
impl From<&zirbana_ssh::Client> for Host {
    fn from(client: &zirbana_ssh::Client) -> Self { Self::Ssh(client.clone()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn configured() -> Result<Option<PathBuf>, DockerError> {
    let host = bollard::context::resolve_host("")?;
    match host.split_once("://").unwrap_or(("unix", &host)) {
        ("unix", "") => Ok(None),
        ("unix", socket) if Path::new(socket).is_absolute() => Ok(Some(socket.into())),
        ("tcp" | "http" | "https" | "ssh", _) => {
            tracing::info!(%host, "Docker's configured endpoint is no local socket, so this computer's own engine is used");
            Ok(None)
        }
        _ => Err(DockerError::UnsupportedHost { host }),
    }
}

#[must_use]
pub fn desktop(home: &Path) -> PathBuf {
    home.join(cfg_select! {
        target_os = "macos" => ".docker/run/docker.sock",
        _ => ".docker/desktop/docker.sock",
    })
}

#[must_use]
pub fn rootless() -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|path| path.is_absolute());
    runtime.unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", rustix::process::getuid().as_raw()))).join("docker.sock")
}
