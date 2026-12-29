#[cfg(target_os = "linux")]
use core::net::Ipv4Addr;
#[cfg(target_os = "linux")]
use core::time::Duration;
use std::env;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

#[cfg(target_os = "linux")]
use tokio::{net::TcpStream, time};
use zirbana_deployment::development::docker::LocalEngine;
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

#[cfg(target_os = "linux")]
pub(super) async fn listening(address: Ipv4Addr, port: u16, within: Duration) -> io::Result<()> {
    let mut attempts = time::interval(Duration::from_millis(20));
    attempts.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    time::timeout(within, async {
        loop {
            attempts.tick().await;
            match TcpStream::connect((address, port)).await {
                Ok(_) => break Ok(()),
                Err(error) if error.kind() == ErrorKind::ConnectionRefused => (),
                Err(error) => break Err(error),
            }
        }
    })
    .await?
}
