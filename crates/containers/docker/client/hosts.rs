use core::time::Duration;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zirbana_machine::Machine;
use zirbana_machine::docker::{GROUP, Installation, RELEASE};

use crate::client::Docker;
use crate::errors::DockerError;

// --- [VALUES] --------------------------------------------------------------------------

pub const SYSTEM_SOCKET: &str = "/var/run/docker.sock";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Host {
    pub machine: Machine,
    pub socket: Arc<Path>,
    pub is_virtual: bool = false,
}

impl From<Machine> for Host {
    fn from(machine: Machine) -> Self { Self { machine, socket: Path::new(SYSTEM_SOCKET).into(), .. } }
}

impl Host {
    pub fn socket(path: &Path) -> Self { Self { machine: Machine::LOCAL, socket: path.into(), .. } }

    pub fn virtual_machine(path: &Path) -> Self { Self { is_virtual: true, ..Self::socket(path) } }

    pub fn local_socket(&self) -> Option<&Path> { self.machine.is_local().then_some(&self.socket) }

    pub fn engine_socket(&self) -> &Path {
        let is_translated = self.is_virtual || self.machine.is_local() && !cfg!(target_os = "linux");
        if is_translated { Path::new(SYSTEM_SOCKET) } else { &self.socket }
    }

    pub async fn answer(self, within: Duration) -> Result<Docker, DockerError> {
        let docker = Docker::connect(self)?;
        docker.answers(within).await.map(|()| docker)
    }

    pub async fn prepare(machine: Machine, receipt: &Path, within: Duration) -> Result<Machine, DockerError> {
        let answering = async |release: Option<&_>| {
            let installation = Installation::observe(&machine, GROUP).await?;
            let release = release.or(installation.release.as_ref()).unwrap_or(&RELEASE).clone();
            let prepared = installation.prepare(machine.clone(), &release, receipt, within).await?;
            Docker::connect(prepared.clone().into())?.daemon().await.map(|_| prepared)
        };
        match answering(None).await {
            Err(DockerError::Outdated { .. }) => answering(Some(&RELEASE)).await,
            settled => settled,
        }
    }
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

pub fn desktop(home: &Path) -> PathBuf {
    home.join(cfg_select! {
        target_os = "macos" => ".docker/run/docker.sock",
        _ => ".docker/desktop/docker.sock",
    })
}

pub fn rootless() -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|path| path.is_absolute());
    runtime.unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", rustix::process::getuid().as_raw()))).join("docker.sock")
}
