use std::io::ErrorKind;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::net::UnixStream;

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

    pub async fn answer(self) -> Result<Option<Docker>, DockerError> {
        match &self {
            Self::Socket(socket) | Self::VirtualMachine(socket) => match UnixStream::connect(socket).await {
                Ok(_) => Docker::connect(self).map(Some),
                Err(stopped) if matches!(stopped.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Ok(None),
                Err(source) => Err(DockerError::Unreachable { socket: socket.to_path_buf(), source }),
            },
            #[cfg(feature = "ssh")]
            Self::Ssh(_) => Docker::connect(self).map(Some),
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
    match Path::new(host.strip_prefix("unix://").unwrap_or(&host)) {
        _ if host.is_empty() => Ok(None),
        socket if socket.is_absolute() => Ok(Some(socket.to_owned())),
        _ => Err(DockerError::UnsupportedHost { host }),
    }
}

pub fn desktop(home: &Path) -> Result<Option<PathBuf>, DockerError> { existing([home.join(".docker/run/docker.sock"), PathBuf::from(SYSTEM_SOCKET)]) }

pub fn rootless() -> Result<Option<PathBuf>, DockerError> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|path| path.is_absolute());
    existing([runtime.unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", rustix::process::getuid().as_raw()))).join("docker.sock")])
}

fn existing(sockets: impl IntoIterator<Item = PathBuf>) -> Result<Option<PathBuf>, DockerError> {
    sockets
        .into_iter()
        .map(|path| match fs_err::metadata(&path) {
            Ok(file) => Ok(file.file_type().is_socket().then_some(path)),
            Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(None),
            Err(source) => Err(source.into()),
        })
        .find_map(Result::transpose)
        .transpose()
}
