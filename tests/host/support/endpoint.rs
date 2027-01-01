use std::env;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::sync::LazyLock;

use zirbana_deployment::host::docker::LocalEngine;
use zirbana_deployment::host::paths::EngineHome;
use zirbana_docker::Docker;
use zirbana_docker_tests::{BUSYBOX, Catalog, pull};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn docker_host() -> io::Result<String> {
    let reached = local_engine()?.host();
    let socket = reached.local_socket().ok_or_else(|| io::Error::other(format!("{reached:?} has no local socket")))?;
    socket.to_str().map(|path| format!("unix://{path}")).ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, format!("Docker cannot receive socket path {} through DOCKER_HOST", socket.display())))
}

pub(crate) async fn local_docker() -> io::Result<Docker> { local_engine()?.connect().await.map_err(io::Error::other) }

fn local_engine() -> io::Result<LocalEngine<'static>> {
    static HOME: LazyLock<Option<PathBuf>> = LazyLock::new(|| env::var_os("HOME").map(PathBuf::from));
    pull(&[Catalog::Engine.references()?, vec![BUSYBOX.to_owned()]].concat())?;
    let home = HOME.as_deref().ok_or_else(|| io::Error::new(ErrorKind::NotFound, "no home holds the Docker configuration"))?;
    LocalEngine::find(EngineHome::User(home)).map_err(io::Error::other)
}
