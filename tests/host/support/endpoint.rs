use std::path::PathBuf;
use std::{env, io};

use zirbana_docker::{Docker, configured, endpoint, local, stopped};
use zirbana_document::SYSTEM;
use zirbana_plan::EngineHome;

fn user_home() -> io::Result<PathBuf> { env::var_os("HOME").map(PathBuf::from).ok_or_else(|| io::Error::other("no home holds the Docker configuration")) }

pub(crate) fn docker_socket() -> io::Result<PathBuf> {
    let home = user_home()?;
    let home = EngineHome::User(&home);
    Ok(configured(SYSTEM, home).map_err(io::Error::other)?.unwrap_or_else(|| endpoint(SYSTEM, home)))
}

pub(crate) fn docker_host() -> io::Result<String> { Ok(format!("unix://{}", docker_socket()?.display())) }

pub(crate) async fn local_docker() -> io::Result<Docker> {
    let home = user_home()?;
    let home = EngineHome::User(&home);
    local(SYSTEM, home).await.map_err(io::Error::other)?.ok_or_else(|| io::Error::other(stopped(SYSTEM, home)))
}
