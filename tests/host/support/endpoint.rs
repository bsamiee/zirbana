use std::env;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use zirbana_deployment::development::guest::{connect, stopped};
use zirbana_deployment::host::paths::EngineHome;
use zirbana_docker::{Docker, DockerError};

fn user_home() -> io::Result<PathBuf> {
    env::var_os("HOME").filter(|home| !home.is_empty()).map(PathBuf::from).ok_or_else(|| io::Error::new(ErrorKind::NotFound, "no home holds the Docker configuration"))
}

pub(crate) fn docker_host() -> io::Result<String> {
    let home = user_home()?;
    let socket = match stopped(EngineHome::User(&home)) {
        DockerError::Stopped { socket } => Ok(socket),
        failure => Err(io::Error::other(failure)),
    }?;
    socket.to_str().map(|path| format!("unix://{path}")).ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, format!("Docker cannot receive socket path {} through DOCKER_HOST", socket.display())))
}

pub(crate) async fn local_docker() -> io::Result<Docker> {
    let home = user_home()?;
    let home = EngineHome::User(&home);
    connect(home).await.map_err(io::Error::other)?.ok_or_else(|| io::Error::other(stopped(home)))
}
