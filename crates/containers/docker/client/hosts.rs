use std::io::ErrorKind;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zirbana_filesystem::existing;

use crate::client::Docker;
use crate::errors::{ConnectionError, DockerError};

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
    pub fn engine_socket(&self) -> &Path {
        match self {
            Self::Socket(path) if cfg!(target_os = "linux") => path,
            _ => Path::new(SYSTEM_SOCKET),
        }
    }

    pub async fn answer(self) -> Result<Docker, DockerError> {
        let docker = Docker::connect(self)?;
        match docker.api().ping().await.map_err(DockerError::from) {
            Err(DockerError::Unreachable(ConnectionError::Socket { socket, source })) if matches!(source.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) =>
                Err(DockerError::Stopped { socket, source }),
            Err(failure) if failure.status().is_none() => Err(failure),
            Ok(_) | Err(_) => Ok(docker),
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

pub fn desktop(home: &Path) -> Result<Option<PathBuf>, DockerError> { listening([home.join(".docker/run/docker.sock"), PathBuf::from(SYSTEM_SOCKET)]) }

pub fn rootless() -> Result<Option<PathBuf>, DockerError> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|path| path.is_absolute());
    listening([runtime.unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", rustix::process::getuid().as_raw()))).join("docker.sock")])
}

fn listening(sockets: impl IntoIterator<Item = PathBuf>) -> Result<Option<PathBuf>, DockerError> {
    let mut held = sockets.into_iter().map(|path| Ok(existing(fs_err::metadata(&path))?.filter(|file| file.file_type().is_socket()).map(|_| path)));
    held.find_map(Result::transpose).transpose()
}
