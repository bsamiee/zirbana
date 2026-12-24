use std::env;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use zirbana_deployment::development::guest::{connect, host};
use zirbana_deployment::host::paths::EngineHome;
use zirbana_docker::{Docker, Host};

fn user_home() -> io::Result<PathBuf> {
    env::var_os("HOME").filter(|home| !home.is_empty()).map(PathBuf::from).ok_or_else(|| io::Error::new(ErrorKind::NotFound, "no home holds the Docker configuration"))
}

pub(crate) fn docker_host() -> io::Result<String> {
    let home = user_home()?;
    let socket = match host(EngineHome::User(&home)).map_err(io::Error::other)? {
        Host::Socket(socket) | Host::VirtualMachine(socket) => Ok(socket),
        reached => Err(io::Error::other(format!("{reached:?} has no local socket"))),
    }?;
    socket.to_str().map(|path| format!("unix://{path}")).ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, format!("Docker cannot receive socket path {} through DOCKER_HOST", socket.display())))
}

pub(crate) async fn local_docker() -> io::Result<Docker> {
    let home = user_home()?;
    connect(EngineHome::User(&home)).await.map_err(io::Error::other)
}
