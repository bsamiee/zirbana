use core::{pin::pin, time::Duration};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::StreamExt;
use tokio::time::timeout;

use crate::client::{Docker, pauses};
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

    pub async fn ping(self) -> Result<Docker, DockerError> {
        let docker = Docker::connect(self)?;
        docker.ping().await.map(|()| docker)
    }

    pub async fn wait(self, limit: Duration) -> Result<Docker, DockerError> {
        let docker = Docker::connect(self)?;
        let mut last = None;
        let answering = async {
            let mut pauses = pin!(pauses(Duration::from_secs(1)));
            loop {
                match docker.ping().await {
                    Err(failure) if failure.is_disconnected() => last = Some(failure),
                    answered => break answered,
                }
                pauses.next().await;
            }
        };
        let answered = timeout(limit, answering).await;
        answered.unwrap_or_else(|source| Err(last.unwrap_or_else(|| DockerError::TimedOut { subject: "ping".to_owned(), source }))).map(|()| docker)
    }

    pub async fn answer(self, within: Duration) -> Result<Docker, DockerError> {
        match within {
            Duration::ZERO => self.ping().await,
            limit => self.wait(limit).await,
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
