use core::error::Error;
use core::pin::pin;
use core::time::Duration;
use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::Stdio;

use bollard::models::EventMessageTypeEnum::CONTAINER;
use bollard::models::{EventMessage, VolumeCreateRequest};
use bollard::query_parameters::{EventsOptions, RemoveVolumeOptions, WaitContainerOptions};
use futures::TryStreamExt;
use futures::future::{join, join_all};
use jiff::Timestamp;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tempfile::TempDir;
use tokio::process::{Child, Command};
use tokio::time;
use zirbana_deployment::host::paths::EngineHome;
use zirbana_deployment::ownership::{NAMESPACE, home_identity, labelled};
use zirbana_docker::{Docker, DockerError, Host, Label, Project};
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
        Ok(_) | Err(DockerError::Engine(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. })) => Ok(()),
        Err(error) => Err(io::Error::other(error)),
    });
    time::timeout(Duration::from_secs(30), join_all(leaving)).await.map_err(|_| io::Error::new(ErrorKind::TimedOut, format!("some of {ids:?} stay")))?.into_iter().collect()
}

pub(crate) async fn changes<T>(docker: &Docker, project: &Project, work: impl Future<Output = Result<T, Box<dyn Error>>>) -> Result<(T, Vec<String>), Box<dyn Error>> {
    let filters = HashMap::from([("type".to_owned(), ["container", "volume"].map(str::to_owned).into())]);
    let mut events = pin!(docker.api().events(Some(EventsOptions { since: Some(Timestamp::now().as_second().to_string()), until: None, filters: Some(filters) })));
    let mut until = async |marker: &str| -> Result<Vec<EventMessage>, Box<dyn Error>> {
        let mut read = Vec::new();
        while let Some(event) = events.try_next().await? {
            if event.actor.as_ref().and_then(|actor| actor.id.as_deref()) == Some(marker) {
                return Ok(read);
            }
            read.push(event);
        }
        Err("Docker ended its events".into())
    };
    let mark = async |marker: &str| -> Result<(), Box<dyn Error>> {
        let volume = VolumeCreateRequest { name: Some(marker.to_owned()), labels: Some(project.labels()), ..VolumeCreateRequest::default() };
        docker.api().create_volume(volume).await?;
        Ok(docker.api().remove_volume(marker, None::<RemoveVolumeOptions>).await?)
    };
    let [opened, closed] = ["opened", "closed"].map(unique);
    let (before, marked_open) = join(until(&opened), mark(&opened)).await;
    before.and(marked_open)?;
    let (read, (done, marked)) = join(until(&closed), async { (work.await, mark(&closed).await) }).await;
    let (done, read) = marked.and(done).and_then(|done| Ok((done, read?)))?;
    let ours = read.into_iter().filter(|event| event.typ == Some(CONTAINER)).filter_map(|event| {
        let (action, actor) = (event.action?, event.actor?);
        let is_change = !["exec_", "health_status"].iter().any(|looked| action.starts_with(looked));
        (is_change && labelled(actor.attributes.as_ref(), Label::Project) == Some(&project.name)).then(|| Some(format!("{action} {} {}", actor.id?, actor.attributes?.get("name")?)))?
    });
    Ok((done, ours.collect()))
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
