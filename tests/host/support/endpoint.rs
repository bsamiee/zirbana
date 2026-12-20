use std::env;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use zirbana_docker::endpoint::{Docker, configured, endpoint, local, stopped};
use zirbana_document::host::SYSTEM;
use zirbana_plan::folder::EngineHome;

fn user_home() -> io::Result<PathBuf> {
    env::var_os("HOME").filter(|home| !home.is_empty()).map(PathBuf::from).ok_or_else(|| io::Error::new(ErrorKind::NotFound, "no home holds the Docker configuration"))
}

pub(crate) fn docker_socket() -> io::Result<PathBuf> {
    let home = user_home()?;
    let home = EngineHome::User(&home);
    Ok(configured(SYSTEM, home).map_err(io::Error::other)?.unwrap_or_else(|| endpoint(SYSTEM, home)))
}

pub(crate) fn docker_host() -> io::Result<String> {
    let socket = docker_socket()?;
    socket.to_str().map(|path| format!("unix://{path}")).ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, format!("Docker cannot receive socket path {socket:?} through DOCKER_HOST")))
}

pub(crate) async fn local_docker() -> io::Result<Docker> {
    let home = user_home()?;
    let home = EngineHome::User(&home);
    local(SYSTEM, home).await.map_err(io::Error::other)?.ok_or_else(|| io::Error::other(stopped(SYSTEM, home)))
}
