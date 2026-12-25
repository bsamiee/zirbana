use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::Stdio;

use bollard::errors::Error;
use bollard::query_parameters::WaitContainerOptions;
use futures::{StreamExt, stream};
use itertools::Itertools;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
#[cfg(target_os = "macos")]
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::process::{Child, Command};
use tokio::time;
#[cfg(target_os = "macos")]
use zirbana::app::process::{Restart, Start, Supervision};
#[cfg(target_os = "macos")]
use zirbana::daemon::{Daemon, Scope};
#[cfg(target_os = "macos")]
use zirbana::project::{DocumentError, Project, Version};
use zirbana_deployment::host::paths::EngineHome;
use zirbana_deployment::ownership::{NAMESPACE, home_identity};
use zirbana_docker::{Docker, DockerError, Host, Label};
use zirbana_docker_tests::Object;
use zirbana_leases::LeaseError;
use zirbana_leases::server::wait_ready;
#[cfg(target_os = "macos")]
use zirbana_placement::resources::Os;
#[cfg(target_os = "macos")]
use zirbana_placement::resources::resolved;
#[cfg(target_os = "macos")]
use zirbana_service_manager::{ProcessState, ServiceManager};

pub(crate) mod container;
pub(crate) mod endpoint;
pub(crate) mod registry;
pub(crate) mod services;
pub(crate) mod shared;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ENGINE: &str = env!("CARGO_BIN_EXE_zirbana");

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn home() -> io::Result<TempDir> { TempDir::new_in("/tmp") }

pub(crate) fn unique(purpose: &str) -> String {
    let suffix = UnwrapErr(SysRng).random::<[u8; 6]>();
    format!("{purpose}-{}", hex::encode(suffix))
}

#[cfg(target_os = "macos")]
pub(crate) fn daemons(system: Os, backend: &str, rows: &Value) -> io::Result<Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>> {
    let document = json!({ "schema": Version::VERSION, "backend": backend, "local": { "daemons": rows } });
    let project = Project::from_json(&serde_json::to_vec(&document)?).map_err(io::Error::other)?;
    resolved(project.document(), system, &zirbana_placement::services::NativeNames::default())
        .map(|resources| resources.daemons)
        .map_err(|refusals| io::Error::other(DocumentError::Rules { document: Box::new(project.into_document()), refusals }))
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

#[cfg(target_os = "macos")]
pub(crate) async fn settled(services: &ServiceManager, scope: zirbana_service_manager::supervision::Scope, name: &str, holds: impl Fn(&ProcessState) -> bool) -> io::Result<ProcessState> {
    let mut last = None;
    let observing = async {
        loop {
            match services.status(scope, name).await.map_err(io::Error::other)?.unwrap_or_default().process {
                observed if holds(&observed) => break Ok(observed),
                observed => last = Some(observed),
            }
            time::sleep(Duration::from_millis(100)).await;
        }
    };
    time::timeout(Duration::from_secs(10), observing).await.map_err(|_| io::Error::new(ErrorKind::TimedOut, format!("{name} under {scope:?} did not reach the requested status, last {last:?}")))?
}

#[cfg(target_os = "macos")]
pub(crate) fn awaited<T: fmt::Debug>(seconds: u16, mut read: impl FnMut() -> io::Result<T>, holds: impl Fn(&T) -> bool) -> io::Result<T> {
    let deadline = time::Instant::now() + Duration::from_secs(u64::from(seconds));
    loop {
        let value = read()?;
        match deadline.checked_duration_since(time::Instant::now()) {
            Some(_) if holds(&value) => break Ok(value),
            Some(remaining) => std::thread::sleep(remaining.min(Duration::from_millis(100))),
            None => break Err(io::Error::new(ErrorKind::TimedOut, format!("observation exceeded {seconds}s, last {value:?}"))),
        }
    }
}

pub(crate) async fn removed(docker: &Docker, ids: Vec<String>) -> io::Result<()> {
    let options = WaitContainerOptions { condition: "removed".to_owned() };
    let deadline = time::Instant::now() + Duration::from_secs(30);
    let wait = async |id: &str| match time::timeout_at(deadline, docker.wait_exit(id, Some(options.clone()))).await? {
        Err(DockerError::Engine(Error::DockerResponseServerError { status_code: 404, .. })) => Ok(()),
        outcome => container::exit_code(outcome).map(drop),
    };
    completed(failures(&ids, |id| format!("wait for removal of container `{id}`"), wait).await)
}

// --- [SESSION] -------------------------------------------------------------------------

pub(crate) fn leases(home: &Path) -> io::Result<Command> {
    let mut command = Command::new(ENGINE);
    command.args(["internal", "leases", "--home"]).arg(home).env("DOCKER_HOST", endpoint::docker_host()?).stdin(Stdio::null());
    Ok(command)
}

pub(crate) async fn session(home: &Path) -> io::Result<Child> {
    let mut child = leases(home)?.args(["--grace", "2s", "--idle", "5s"]).env("HOME", home).stdout(Stdio::piped()).stderr(Stdio::inherit()).kill_on_drop(true).spawn()?;
    let deadline = Duration::from_secs(10);
    let listening = async {
        let stdout = child.stdout.take().ok_or_else(|| io::Error::other("the session process opened no stdout"))?;
        time::timeout(deadline, wait_ready(stdout)).await?.map_err(|source| {
            let kind = match &source {
                LeaseError::Closed => ErrorKind::UnexpectedEof,
                LeaseError::Io(io) => io.kind(),
                _ => ErrorKind::Other,
            };
            io::Error::new(kind, source)
        })
    }
    .await;
    match listening {
        Ok(()) => Ok(child),
        Err(start) => {
            let reaped = match child.try_wait() {
                Ok(Some(_)) => Ok(()),
                Ok(None) => time::timeout(deadline, child.kill()).await.map_err(io::Error::from).flatten(),
                Err(source) => Err(source),
            };
            paired(Err(start), reaped, || ["read session startup".to_owned(), "reap the session process".to_owned()]).map(|(started, ())| started)
        }
    }
}

// --- [OUTCOMES] ------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[error("{subject}: {source}")]
struct Failure {
    subject: String,
    source: io::Error,
}

#[derive(Debug)]
struct Failures(Vec<Failure>);

impl fmt::Display for Failures {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}", self.0.iter().format("\n")) }
}

impl core::error::Error for Failures {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> { self.0.first().map(|error| -> &(dyn core::error::Error + 'static) { &error.source }) }
}

fn completed(failures: impl IntoIterator<Item = Failure>) -> io::Result<()> {
    let errors = failures.into_iter().sorted_unstable_by(|left, right| left.subject.cmp(&right.subject)).collect::<Vec<_>>();
    match errors.first() {
        Some(first) => Err(io::Error::new(first.source.kind(), Failures(errors))),
        None => Ok(()),
    }
}

async fn failures(names: &[String], subject: impl Fn(&str) -> String, operation: impl AsyncFn(&str) -> io::Result<()>) -> Vec<Failure> {
    stream::iter(names.iter().map(String::as_str).unique())
        .map(async |name| operation(name).await.err().map(|source| Failure { subject: subject(name), source }))
        .buffer_unordered(std::thread::available_parallelism().map_or(1, NonZero::get))
        .filter_map(core::future::ready)
        .collect()
        .await
}

fn paired<T, U>(primary: io::Result<T>, other: io::Result<U>, subjects: impl FnOnce() -> [String; 2]) -> io::Result<(T, U)> {
    let failed = |subject, source: io::Error| io::Error::new(source.kind(), Failure { subject, source });
    match (primary, other) {
        (Ok(value), Ok(other)) => Ok((value, other)),
        (Err(source), Ok(_)) => {
            let [subject, _] = subjects();
            Err(failed(subject, source))
        }
        (Ok(_), Err(source)) => {
            let [_, subject] = subjects();
            Err(failed(subject, source))
        }
        (Err(primary), Err(other)) => Err(io::Error::new(primary.kind(), Failures(subjects().into_iter().zip([primary, other]).map(|(subject, source)| Failure { subject, source }).collect()))),
    }
}
