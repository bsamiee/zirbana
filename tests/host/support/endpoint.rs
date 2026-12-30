use std::env;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use zirbana_deployment::host::docker::LocalEngine;
use zirbana_deployment::host::paths::EngineHome;
use zirbana_docker::Docker;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn user_home() -> io::Result<PathBuf> {
    env::var_os("HOME").filter(|home| !home.is_empty()).map(PathBuf::from).ok_or_else(|| io::Error::new(ErrorKind::NotFound, "no home holds the Docker configuration"))
}

pub(crate) fn docker_host() -> io::Result<String> {
    let home = user_home()?;
    let reached = LocalEngine::find(EngineHome::User(&home)).map_err(io::Error::other)?.host();
    let socket = reached.local_socket().ok_or_else(|| io::Error::other(format!("{reached:?} has no local socket")))?;
    socket.to_str().map(|path| format!("unix://{path}")).ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, format!("Docker cannot receive socket path {} through DOCKER_HOST", socket.display())))
}

pub(crate) async fn local_docker() -> io::Result<Docker> {
    let home = user_home()?;
    LocalEngine::find(EngineHome::User(&home)).map_err(io::Error::other)?.connect().await.map_err(io::Error::other)
}
