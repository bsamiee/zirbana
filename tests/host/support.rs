use core::error::Error;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::Path;
use std::process::{Output, Stdio};

use bollard::models::ContainerSummaryStateEnum::RUNNING;
use bollard::models::EventMessageTypeEnum::CONTAINER;
use bollard::models::{EventMessage, VolumeCreateRequest};
use bollard::query_parameters::{EventsOptions, RemoveVolumeOptions};
use futures::TryStreamExt;
use futures::future::join;
use jiff::Timestamp;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rustix::process::{Pid, Signal, kill_process, kill_process_group};
use serde::Deserialize;
use tempfile::TempDir;
use tokio::process::{Child, Command};
use tokio::time;
use zirbana_deployment::host::paths::EngineHome;
use zirbana_deployment::ownership::{NAMESPACE, home_identity, labelled};
#[cfg(target_os = "linux")]
use zirbana_deployment::state::DeploymentIdentity;
use zirbana_docker::{Docker, Host, Label, Project};
use zirbana_docker_tests::Object;
use zirbana_faults::Line;
use zirbana_leases::server::wait_ready;

pub(crate) mod checkout;
pub(crate) mod container;
pub(crate) mod endpoint;
#[cfg(target_os = "linux")]
pub(crate) mod machine;
#[cfg(target_os = "linux")]
pub(crate) mod names;
#[cfg(target_os = "linux")]
pub(crate) mod registry;
pub(crate) mod services;
pub(crate) mod shared;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const BUSYBOX: &str = "public.ecr.aws/docker/library/busybox:1.37.0@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";

pub(crate) const ENGINE: &str = env!("CARGO_BIN_EXE_zirbana");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct Report {
    #[cfg(target_os = "linux")]
    pub(crate) release: Option<DeploymentIdentity>,
    #[cfg(target_os = "linux")]
    #[serde(default)]
    pub(crate) released: BTreeSet<String>,
    #[serde(default)]
    pub(crate) withheld: BTreeMap<String, BTreeSet<String>>,
    pub(crate) failures: Vec<String>,
}

impl Report {
    pub(crate) fn read(Output { stdout, stderr, .. }: &Output) -> Result<Self, Box<dyn Error>> {
        Ok(zirbana::decoding::read(stdout).map_err(|error| format!("{error}: {}{}", String::from_utf8_lossy(stderr), String::from_utf8_lossy(stdout)))?)
    }

    pub(crate) fn whole(self) -> Result<(), Box<dyn Error>> {
        let Self { withheld, failures, .. } = self;
        (failures.is_empty() && withheld.is_empty()).ok_or_else(|| format!("{failures:?} hold back {withheld:?}").into())
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn home() -> io::Result<TempDir> { TempDir::new_in("/tmp") }

pub(crate) fn signal_worker(follower: &Child, signal: Signal) -> io::Result<()> {
    let parent = follower.id().ok_or_else(|| io::Error::other("the client exited before its worker"))?;
    let children = cfg_select! {
        target_os = "linux" => fs_err::read_to_string(format!("/proc/{parent}/task/{parent}/children"))?,
        _ => String::from_utf8(std::process::Command::new("pgrep").args(["-P", &parent.to_string(), "."]).output()?.stdout).map_err(io::Error::other)?,
    };
    let worker = children.trim().parse().ok().and_then(Pid::from_raw).ok_or_else(|| io::Error::other(format!("expected one worker of {parent}, found {children:?}")))?;
    match signal {
        Signal::KILL => kill_process_group(worker, signal),
        _ => kill_process(worker, signal),
    }
    .map_err(Into::into)
}

pub(crate) async fn interrupt_worker(line: &Line, command: &mut Command, signal: Signal) -> io::Result<bool> {
    let mut follower = command.stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    match line.until_killed(follower.wait()).await.transpose()? {
        Some(_) => Ok(false),
        None => {
            signal_worker(&follower, signal)?;
            follower.wait().await.map(|status| !status.success())
        }
    }
}

pub(crate) fn unique(purpose: &str) -> String {
    let suffix = UnwrapErr(SysRng).random::<[u8; 6]>();
    format!("{purpose}-{}", hex::encode(suffix))
}

// --- [OWNERSHIP]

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

// --- [OBSERVATION]

pub(crate) fn succeeded(Output { status, stdout, stderr }: Output) -> Result<String, Box<dyn Error>> {
    let printed = String::from_utf8(stdout)?;
    if status.success() { Ok(printed) } else { Err(format!("{status}\n{printed}\n{}", String::from_utf8_lossy(&stderr)).into()) }
}

pub(crate) async fn running(docker: &Docker, project: &Project) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let listed = docker.project_containers(project).await?.into_iter().filter(|held| held.state == Some(RUNNING));
    let prefix = project.container_name("");
    let named = listed.map(|held| Some((held.names?.into_iter().next()?.trim_start_matches('/').trim_start_matches(&prefix).to_owned(), held.id?)));
    Ok(named.collect::<Option<_>>().ok_or("Docker omitted a container's name or ID")?)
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

// --- [SESSION]

pub(crate) async fn session(home: &Path) -> io::Result<Child> { session_on(home, &endpoint::local_docker().await?, true).await }

pub(crate) async fn session_on(home: &Path, docker: &Docker, reaper: bool) -> io::Result<Child> {
    let daemon = docker.api().info().await.map_err(io::Error::other)?.id.ok_or_else(|| io::Error::other("Docker reported no daemon ID"))?;
    let socket = docker.host().local_socket().ok_or_else(|| io::Error::other("expected a local Docker socket"))?;
    let mut child = Command::new(ENGINE)
        .args(["internal", "leases", "--docker-socket"])
        .arg(socket)
        .args(["--daemon", &daemon, "--grace", "2s", "--idle", "5s", "--reaper", &reaper.to_string()])
        .env("HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let output = child.stdout.take().ok_or_else(|| io::Error::other("the lease server has no output"))?;
    time::timeout(Duration::from_secs(90), wait_ready(output)).await?.map_err(io::Error::other)?;
    Ok(child)
}
