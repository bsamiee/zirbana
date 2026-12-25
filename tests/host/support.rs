use core::time::Duration;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::Stdio;

use bollard::errors::Error;
use bollard::query_parameters::WaitContainerOptions;
use futures::future::join_all;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tempfile::TempDir;
use tokio::process::{Child, Command};
use tokio::time;
use zirbana_deployment::host::paths::EngineHome;
use zirbana_deployment::ownership::{NAMESPACE, home_identity};
use zirbana_docker::{Docker, DockerError, Host, Label};
use zirbana_docker_tests::Object;
use zirbana_leases::server::wait_ready;

pub(crate) mod checkout;
pub(crate) mod container;
pub(crate) mod endpoint;
#[cfg(target_os = "linux")]
pub(crate) mod machine;
pub(crate) mod registry;
pub(crate) mod services;
pub(crate) mod shared;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const BUSYBOX: &str = "public.ecr.aws/docker/library/busybox:1.37.0@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";

pub(crate) const ENGINE: &str = env!("CARGO_BIN_EXE_zirbana");

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn home() -> io::Result<TempDir> { TempDir::new_in("/tmp") }

pub(crate) fn unique(purpose: &str) -> String {
    let suffix = UnwrapErr(SysRng).random::<[u8; 6]>();
    format!("{purpose}-{}", hex::encode(suffix))
}

// --- [OWNERSHIP] -----------------------------------------------------------------------

pub(crate) fn own(docker: &Docker, objects: &[Object<'_>]) -> io::Result<()> {
    let engine = match docker.host() {
        Host::Socket(path) | Host::VirtualMachine(path) => format!("unix://{}", path.display()),
        Host::Ssh(client) => format!("ssh://{}@{}:{}", client.user(), client.host(), client.port()),
        other => return Err(io::Error::other(format!("no reaper reaches {other:?}"))),
    };
    zirbana_docker_tests::own(Some(&engine), objects)
}

pub(crate) fn own_project(docker: &Docker, project: &str) -> io::Result<()> { own(docker, &[Object::Labelled(&NAMESPACE.key(Label::Project), project)]) }

pub(crate) fn own_home(docker: &Docker, home: &Path) -> io::Result<String> {
    let identity = home_identity(EngineHome::User(home))?;
    own(docker, &[Object::Labelled(&NAMESPACE.key(Label::Home), &identity)])?;
    Ok(identity)
}

// --- [OBSERVATION] ---------------------------------------------------------------------

pub(crate) async fn removed(docker: &Docker, ids: Vec<String>) -> io::Result<()> {
    let options = || Some(WaitContainerOptions { condition: "removed".to_owned() });
    let leaving = ids.iter().map(async |id| match docker.wait_exit(id, options()).await {
        Ok(_) | Err(DockerError::Engine(Error::DockerResponseServerError { status_code: 404, .. })) => Ok(()),
        Err(error) => Err(io::Error::other(error)),
    });
    time::timeout(Duration::from_secs(30), join_all(leaving)).await.map_err(|_| io::Error::new(ErrorKind::TimedOut, format!("some of {ids:?} stay")))?.into_iter().collect()
}

// --- [SESSION] -------------------------------------------------------------------------

pub(crate) fn leases(home: &Path) -> io::Result<Command> {
    let mut command = Command::new(ENGINE);
    command.args(["internal", "leases", "--home"]).arg(home).env("DOCKER_HOST", endpoint::docker_host()?).stdin(Stdio::null());
    Ok(command)
}

pub(crate) async fn session(home: &Path) -> io::Result<Child> {
    let mut child = leases(home)?.args(["--grace", "2s", "--idle", "5s"]).env("HOME", home).stdout(Stdio::piped()).stderr(Stdio::inherit()).kill_on_drop(true).spawn()?;
    let output = child.stdout.take().ok_or_else(|| io::Error::other("the lease server has no output"))?;
    time::timeout(Duration::from_secs(20), wait_ready(output)).await?.map_err(io::Error::other)?;
    Ok(child)
}
