use core::error::Error;
use core::pin::pin;
use core::time::Duration;
#[cfg(target_os = "linux")]
use std::collections::BTreeSet;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Output, Stdio};

use bollard::models::ContainerSummaryStateEnum::RUNNING;
use bollard::models::EventMessageTypeEnum::{CONTAINER, VOLUME};
use bollard::models::VolumeCreateRequest;
use bollard::query_parameters::{EventsOptions, RemoveVolumeOptions};
use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rustix::process::{Pid, Signal, kill_process, kill_process_group};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::process::{Child, Command};
use tokio::time;
use zirbana_deployment::host::ownership::{NAMESPACE, home_identity};
use zirbana_deployment::host::paths::EngineHome;
#[cfg(target_os = "linux")]
use zirbana_deployment::state::DeploymentIdentity;
use zirbana_docker::{Docker, Host, Label, Project};
use zirbana_docker_tests::Object;
use zirbana_faults::Failpoint;
use zirbana_leases::server::wait_ready;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod checkout;
#[cfg(target_os = "linux")]
pub(crate) mod deployment;
pub(crate) mod endpoint;
pub(crate) mod examples;
pub(crate) mod fixtures;
#[cfg(target_os = "linux")]
pub(crate) mod machines;
#[cfg(target_os = "linux")]
pub(crate) mod names;
pub(crate) mod services;
pub(crate) mod stores;
#[cfg(target_os = "linux")]
pub(crate) mod suppliers;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const BUSYBOX: &str = "public.ecr.aws/docker/library/busybox:1.37.0@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";

pub(crate) const ENGINE: &str = env!("CARGO_BIN_EXE_zirbana");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(from = "Applied")]
pub(crate) struct Report {
    pub(crate) status: Option<ExitStatus>,
    #[cfg(target_os = "linux")]
    pub(crate) release: Option<DeploymentIdentity>,
    #[cfg(target_os = "linux")]
    pub(crate) released: BTreeSet<String>,
    pub(crate) withheld: BTreeMap<String, BTreeMap<String, Value>>,
    pub(crate) rolling: BTreeMap<String, Value>,
    pub(crate) failures: Vec<String>,
    told: String,
}

#[derive(Deserialize)]
struct Variant<T> {
    value: T,
}

#[derive(Deserialize)]
struct Applied {
    #[cfg(target_os = "linux")]
    release: Option<DeploymentIdentity>,
    #[cfg(target_os = "linux")]
    #[serde(default)]
    released: BTreeSet<String>,
    #[serde(default)]
    unfinished: BTreeMap<String, Unfinished>,
    failures: Vec<String>,
    unscheduled: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Unfinished {
    Pending(String),
    Failed(String),
    Withheld(BTreeMap<String, Value>),
    Rolling(Value),
}

impl From<Applied> for Report {
    fn from(applied: Applied) -> Self {
        let unfinished = applied.unfinished.into_iter().map(|(address, unfinished)| match unfinished {
            Unfinished::Withheld(needs) => (Some((address, needs)), None, None),
            Unfinished::Rolling(rollout) => (None, Some((address, rollout)), None),
            Unfinished::Pending(reason) | Unfinished::Failed(reason) => (None, None, Some(format!("{address}: {reason}"))),
        });
        let (withheld, rolling, failures): (Vec<_>, Vec<_>, Vec<_>) = unfinished.multiunzip();
        Self {
            status: None,
            #[cfg(target_os = "linux")]
            release: applied.release,
            #[cfg(target_os = "linux")]
            released: applied.released,
            withheld: withheld.into_iter().flatten().collect(),
            rolling: rolling.into_iter().flatten().collect(),
            failures: failures.into_iter().flatten().chain(applied.failures).chain(applied.unscheduled).collect(),
            told: String::new(),
        }
    }
}

impl Report {
    pub(crate) fn read(output: &Output) -> Result<Self, Box<dyn Error>> {
        const WAITING_FOR_A_PERSON: i32 = 3;
        let report = variant::<Self>(&output.stdout).map_err(|error| format!("{error}: {output:?}"))?;
        let agrees = match (ExitCode::try_from(output.status), report.failures.as_slice()) {
            (Ok(ExitCode::Ok), []) => report.rolling.is_empty(),
            (Ok(ExitCode::DataErr | ExitCode::Unavailable | ExitCode::TempFail | ExitCode::NoPerm), [_, ..]) => true,
            (Err(_), []) => output.status.code() == Some(WAITING_FOR_A_PERSON) && !report.rolling.is_empty(),
            (Ok(_) | Err(_), _) => false,
        };
        agrees
            .then_some(Self { status: Some(output.status), told: String::from_utf8_lossy(&output.stderr).into_owned(), ..report })
            .ok_or_else(|| format!("the exit disagrees with the deployment report: {output:?}").into())
    }

    pub(crate) fn whole(self) -> Result<(), Box<dyn Error>> {
        (self.status.is_none_or(|status| status.success()) && self.failures.is_empty() && self.withheld.is_empty() && self.rolling.is_empty())
            .ok_or_else(|| format!("incomplete deployment, which ended with `{}`: {self:?}", self.told.lines().next_back().unwrap_or_default()).into())
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn variant<T: DeserializeOwned>(printed: &[u8]) -> Result<T, Box<dyn Error>> { Ok(zirbana::decoding::read::<Variant<T>>(printed)?.value) }

pub(crate) fn home() -> io::Result<TempDir> { TempDir::new_in("/tmp") }

pub(crate) fn link_sdk(parent: &Path) -> io::Result<()> {
    let packages = parent.join("node_modules");
    fs_err::create_dir(&packages)?;
    fs_err::os::unix::fs::symlink(concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/typescript/zirbana"), packages.join("zirbana"))
}

pub(crate) fn signal_worker(follower: &Child, signal: Signal) -> io::Result<()> { signal_child(follower.id(), signal) }

fn signal_child(parent: Option<u32>, signal: Signal) -> io::Result<()> {
    let parent = parent.ok_or_else(|| io::Error::other("the client exited before its worker"))?;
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

pub(crate) async fn interrupt_worker(point: &Failpoint, command: &mut Command, signal: Signal) -> io::Result<bool> {
    let follower = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let parent = follower.id();
    let mut ending = pin!(follower.wait_with_output());
    let (output, sent) = match point.interrupt(&mut ending, || signal_child(parent, signal)).await?.transpose()? {
        Some(output) => (output, None),
        None => (ending.await?, Some(signal)),
    };
    match (sent, ExitCode::try_from(output.status)) {
        (None, Ok(ExitCode::Ok)) if !point.is_reached() => Ok(false),
        (Some(_), Ok(ExitCode::TempFail)) => Ok(true),
        _ => Err(io::Error::other(format!("{point}, intercepted {}, signal {sent:?}, {output:?}", point.is_reached()))),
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

pub(crate) fn own_home(docker: &Docker, home: &Path) -> io::Result<String> {
    let identity = home_identity(EngineHome::User(home))?;
    own(docker, &[Object::Labelled(&NAMESPACE.key(Label::Home), &identity)])?;
    Ok(identity)
}

// --- [OBSERVATION]

pub(crate) fn succeeded(Output { status, stdout, stderr }: Output) -> Result<String, Box<dyn Error>> {
    status.exit_ok().map_err(|error| format!("{error}\n{}\n{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr)))?;
    Ok(String::from_utf8(stdout)?)
}

pub(crate) async fn running(docker: &Docker, project: &Project) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let listed = docker.project_containers(project).await?.into_iter().filter(|held| held.state == Some(RUNNING));
    let prefix = project.container_name("");
    let named = listed.map(|held| Some((held.names?.into_iter().next()?.trim_start_matches('/').trim_start_matches(&prefix).to_owned(), held.id?)));
    Ok(named.collect::<Option<_>>().ok_or("Docker omitted a container's name or ID")?)
}

pub(crate) async fn changes<T>(docker: &Docker, project: &Project, marker: &str, work: impl Future<Output = Result<T, Box<dyn Error>>>) -> Result<(T, Vec<String>), Box<dyn Error>> {
    let filters = HashMap::from([("type".to_owned(), ["container", "volume"].map(str::to_owned).into())]);
    let options = EventsOptions { since: Some("0".to_owned()), until: None, filters: Some(filters) };
    let mut events = pin!(docker.api().events(Some(options)).fuse());
    let mut until_marker = async |boundary: &str| -> Result<Vec<String>, Box<dyn Error>> {
        let mut read = Vec::new();
        while let Some(event) = events.try_next().await? {
            let Some(actor) = event.actor else { continue };
            match (event.typ, actor.id, event.action) {
                (Some(VOLUME), Some(id), Some(action)) if id == marker && action == boundary => return Ok(read),
                _ if boundary == "create" => (),
                (Some(CONTAINER), _, Some(action)) if action.starts_with("exec_") || action.starts_with("health_status") => (),
                (Some(CONTAINER), id, action) if project.owns(actor.attributes.as_ref()) => {
                    let id = id.ok_or("Docker omitted the container ID")?;
                    let action = action.ok_or_else(|| format!("Docker omitted the action for {id}"))?;
                    let name = actor.attributes.as_ref().and_then(|fields| fields.get("name")).ok_or_else(|| format!("Docker omitted the name of {id} during {action}"))?;
                    read.push(format!("{action} {id} {name}"));
                }
                _ => (),
            }
        }
        Err("Docker ended its events".into())
    };
    let open = async {
        let volume = VolumeCreateRequest { name: Some(marker.to_owned()), ..VolumeCreateRequest::default() };
        docker.api().create_volume(volume).await?;
        Ok::<_, Box<dyn Error>>(())
    };
    let opened = marked(open, until_marker("create")).await.map(drop);
    let run = async {
        let result = match opened {
            Ok(()) => work.await,
            Err(error) => Err(error),
        };
        let closed = docker.api().remove_volume(marker, None::<RemoveVolumeOptions>).await;
        let value = result?;
        closed?;
        Ok(value)
    };
    marked(run, until_marker("destroy")).await
}

async fn marked<T>(operation: impl Future<Output = Result<T, Box<dyn Error>>>, events: impl Future<Output = Result<Vec<String>, Box<dyn Error>>>) -> Result<(T, Vec<String>), Box<dyn Error>> {
    let (mut operation, mut events) = (pin!(operation), pin!(events));
    tokio::select! {
        biased;
        received = &mut events => Ok((operation.await?, received?)),
        result = &mut operation => Ok((result?, time::timeout(Duration::from_secs(30), events).await??)),
    }
}

// --- [SESSION]

pub(crate) async fn session(home: &Path) -> io::Result<Child> { session_on(home, &endpoint::local_docker().await?, true).await }

pub(crate) async fn session_on(home: &Path, docker: &Docker, reaper: bool) -> io::Result<Child> {
    let daemon = docker.api().info().await.map_err(io::Error::other)?.id.ok_or_else(|| io::Error::other("Docker reported no daemon ID"))?;
    let socket = docker.host().local_socket().ok_or_else(|| io::Error::other("expected a local Docker socket"))?;
    let mut child = Command::new(ENGINE)
        .args(["internal", "leases", "--docker-socket"])
        .arg(socket)
        .args(["--daemon", &daemon, "--grace", "0s", "--idle", "5s", "--reaper", &reaper.to_string()])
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
