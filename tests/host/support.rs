use core::pin::pin;
use core::time::Duration;
use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Output, Stdio};

use futures::future::join;
use itertools::Itertools;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rustix::process::{Pid, Signal, kill_process, kill_process_group};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::time::timeout;
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::Failure;
use zirbana_deployment::host::ownership::{NAMESPACE, home_identity};
use zirbana_deployment::host::paths::EngineHome;
#[cfg(target_os = "linux")]
use zirbana_deployment::state::DeploymentIdentity;
use zirbana_docker::{Docker, Host, Label};
use zirbana_docker_tests::Object;
use zirbana_faults::Failpoint;
use zirbana_leases::server::wait_ready;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod checkout;
pub(crate) mod containers;
#[cfg(target_os = "linux")]
pub(crate) mod deployment;
pub(crate) mod endpoint;
pub(crate) mod examples;
pub(crate) mod fixtures;
#[cfg(target_os = "linux")]
pub(crate) mod machines;
#[cfg(target_os = "linux")]
pub(crate) mod names;
pub(crate) mod programs;
pub(crate) mod services;
pub(crate) mod stores;
#[cfg(target_os = "linux")]
pub(crate) mod suppliers;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ENGINE: &str = env!("CARGO_BIN_EXE_zirbana");

pub(crate) const WITHIN: Duration = Duration::from_mins(2);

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
    #[serde(deserialize_with = "reasons")]
    failures: Vec<String>,
    unscheduled: Option<Reason>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Unfinished {
    Pending(Failure),
    Failed(Failure),
    Withheld(BTreeMap<String, Value>),
    Rolling(Value),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Reason {
    Recorded(Failure),
    Text(String),
}

impl From<Reason> for String {
    fn from(reason: Reason) -> Self {
        match reason {
            Reason::Recorded(Failure { message, .. }) | Reason::Text(message) => message,
        }
    }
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
            failures: failures.into_iter().flatten().chain(applied.failures).chain(applied.unscheduled.map(String::from)).collect(),
            told: String::new(),
        }
    }
}

impl Report {
    pub(crate) fn read(output: &Output) -> Outcome<Self> {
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

    pub(crate) fn whole(self) -> Outcome {
        (self.status.is_none_or(|status| status.success()) && self.failures.is_empty() && self.withheld.is_empty() && self.rolling.is_empty())
            .ok_or_else(|| format!("incomplete deployment, which ended with `{}`: {self:?}", self.told.lines().next_back().unwrap_or_default()).into())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) trait Invocation {
    fn through(&mut self, socket: &Path) -> &mut Self;

    async fn within(&mut self, limit: Duration) -> Outcome<Output>;

    async fn text(&mut self) -> Outcome<String>;

    async fn answer<T: DeserializeOwned>(&mut self) -> Outcome<T>;

    async fn refused(&mut self, status: ExitCode) -> Outcome<String>;

    async fn report(&mut self) -> Outcome<Report>;
}

impl Invocation for Command {
    fn through(&mut self, socket: &Path) -> &mut Self { self.env("DOCKER_HOST", format!("unix://{}", socket.display())) }

    async fn within(&mut self, limit: Duration) -> Outcome<Output> {
        let mut running = self.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let (mut told, mut progress) = (Vec::new(), running.stderr.take().ok_or("the engine has no standard error")?);
        let ended = timeout(limit, join(progress.read_to_end(&mut told), running.wait_with_output())).await;
        let (read, output) = ended.map_err(|error| {
            let events = String::from_utf8_lossy(&told).lines().map(str::to_owned).collect_vec();
            let last = events.iter().skip(events.len().saturating_sub(40)).join("\n");
            format!("{:?} after {limit:?}: {error}. The last it told:\n{last}", self.as_std().get_args().collect_vec())
        })?;
        read?;
        Ok(Output { stderr: told, ..output? })
    }

    async fn text(&mut self) -> Outcome<String> { succeeded(self.within(WITHIN).await?) }

    async fn answer<T: DeserializeOwned>(&mut self) -> Outcome<T> { Ok(zirbana::decoding::read(self.arg("--json").text().await?.as_bytes())?) }

    async fn refused(&mut self, status: ExitCode) -> Outcome<String> {
        let output = self.within(WITHIN).await?;
        (ExitCode::try_from(output.status) == Ok(status)).ok_or_else(|| format!("{status:?} is expected of {:?}: {output:?}", self.as_std().get_args().collect_vec()))?;
        Ok(String::from_utf8(output.stderr)?)
    }

    async fn report(&mut self) -> Outcome<Report> { Report::read(&self.arg("--json").within(WITHIN).await?) }
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn variant<T: DeserializeOwned>(printed: &[u8]) -> Outcome<T> { Ok(zirbana::decoding::read::<Variant<T>>(printed)?.value) }

pub(crate) fn reasons<'de, D: Deserializer<'de>>(failures: D) -> Result<Vec<String>, D::Error> { Ok(Vec::<Reason>::deserialize(failures)?.into_iter().map(String::from).collect()) }

pub(crate) fn home() -> io::Result<TempDir> { TempDir::new_in("/tmp") }

pub(crate) fn link_sdk(parent: &Path) -> io::Result<()> {
    let packages = parent.join("node_modules");
    fs_err::create_dir(&packages)?;
    fs_err::os::unix::fs::symlink(concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/typescript/zirbana"), packages.join("zirbana"))
}

pub(crate) fn signal_client(client: &Child, signal: Signal) -> Outcome { Ok(kill_process(client.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the client has ended")?, signal)?) }

pub(crate) fn signal_worker(client: Option<u32>, signal: Signal) -> io::Result<()> {
    let parent = client.ok_or_else(|| io::Error::other("the client exited before its worker"))?;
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
    let (output, sent) = match point.interrupt(&mut ending, || signal_worker(parent, signal)).await?.transpose()? {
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
    let Host { machine, socket, .. } = docker.host();
    let engine = machine.client().map_or_else(|| format!("unix://{}", socket.display()), |client| format!("ssh://{}@{}:{}", client.config().user, client.config().host, client.config().port));
    zirbana_docker_tests::own(Some(&engine), objects)
}

pub(crate) fn own_home(docker: &Docker, home: &Path) -> io::Result<String> {
    let identity = home_identity(EngineHome::User(home))?;
    own(docker, &[Object::Labelled(&NAMESPACE.key(Label::Home), &identity)])?;
    Ok(identity)
}

// --- [OBSERVATION]

pub(crate) fn succeeded(Output { status, stdout, stderr }: Output) -> Outcome<String> {
    status.exit_ok().map_err(|error| format!("{error}\n{}\n{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr)))?;
    Ok(String::from_utf8(stdout)?)
}

// --- [SESSION]

pub(crate) async fn session(home: &Path) -> io::Result<Child> { session_on(home, &endpoint::local_docker().await?, true).await }

pub(crate) async fn session_on(home: &Path, docker: &Docker, reaper: bool) -> io::Result<Child> {
    let daemon = docker.daemon_id().await.map_err(io::Error::other)?;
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
    timeout(Duration::from_secs(90), wait_ready(output)).await?.map_err(io::Error::other)?;
    Ok(child)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use zirbana_docker_tests::BUSYBOX;
