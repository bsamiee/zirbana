use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::Stdio;

use bollard::Docker;
use bollard::query_parameters::WaitContainerOptions;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jsonrpsee_types::Id;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::process::{Child, Command};
use tokio::time;
use tokio_util::codec::FramedRead;
use zirbana_document::definition::Document;
use zirbana_document::host::{Os, Scope};
use zirbana_document::local::Daemon;
use zirbana_document::process::{Keep, Restart, Start};
use zirbana_plan::folder::{EngineHome, Own, Subfolder, kept};
use zirbana_plan::resources::resolved;
use zirbana_session::protocol::{answered, codec};
#[cfg(target_os = "macos")]
use zirbana_supervisor::endpoint::Endpoint;
#[cfg(target_os = "macos")]
use zirbana_supervisor::jobs::{Status, status};

pub(crate) mod cleanup;
pub(crate) mod container;
pub(crate) mod endpoint;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn home() -> io::Result<TempDir> { tempfile::tempdir_in("/tmp") }

pub(crate) fn unique(purpose: &str) -> String {
    let suffix = UnwrapErr(SysRng).random::<[u8; 6]>();
    format!("{purpose}-{}", hex::encode(suffix))
}

pub(crate) fn daemons(system: Os, backend: &str, rows: &Value) -> io::Result<Vec<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>>> {
    let document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": backend, "local": { "daemons": rows } });
    let document = Document::validated(&serde_json::to_vec(&document)?).map_err(io::Error::other)?;
    resolved(&document, system).map(|resources| resources.daemons).map_err(|refusals| io::Error::other(format!("{refusals:?}")))
}

// --- [OBSERVATION] ---------------------------------------------------------------------

#[cfg(target_os = "macos")]
pub(crate) async fn settled(system: Os, scope: Scope, name: &str, holds: impl Fn(&Status) -> bool) -> io::Result<Status> {
    let mut cadence = time::interval(Duration::from_secs(1));
    cadence.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let mut last = None;
    let observing = async {
        loop {
            cadence.tick().await;
            let observed = status(Endpoint::Here(system), scope, name).await.map_err(io::Error::other)?.status;
            match holds(&observed) {
                true => break Ok(observed),
                false => last = Some(observed),
            }
        }
    };
    time::timeout(Duration::from_secs(10), observing).await.map_err(|_| io::Error::new(ErrorKind::TimedOut, format!("{name} under {scope:?} did not reach the requested status, last {last:?}")))?
}

#[cfg(target_os = "macos")]
pub(crate) fn awaited<T>(seconds: u16, mut read: impl FnMut() -> io::Result<T>, holds: impl Fn(&T) -> bool) -> io::Result<T> {
    let deadline = std::time::Instant::now() + Duration::from_secs(u64::from(seconds));
    loop {
        let value = read()?;
        match (holds(&value), deadline.saturating_duration_since(std::time::Instant::now())) {
            (true, _) => break Ok(value),
            (false, Duration::ZERO) => break Err(ErrorKind::TimedOut.into()),
            (false, remaining) => std::thread::sleep(remaining.min(Duration::from_secs(1))),
        }
    }
}

pub(crate) async fn removed(docker: &Docker, ids: Vec<String>) -> io::Result<()> {
    let options = WaitContainerOptions { condition: "removed".to_owned() };
    let deadline = time::Instant::now() + Duration::from_secs(30);
    let wait = async |id: &str| match time::timeout_at(deadline, container::waited(docker, id, Some(options.clone()))).await? {
        Ok(_) | Err(container::WaitError::Daemon(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. })) => Ok(()),
        Err(source) => Err(source.into()),
    };
    completed(failures(&ids, |id| format!("wait for removal of container `{id}`"), wait).await)
}

// --- [SESSION] -------------------------------------------------------------------------

pub(crate) async fn session(home: &Path) -> io::Result<Child> {
    #[derive(Clone, Deserialize)]
    #[serde(rename_all = "lowercase")]
    enum Started {
        Listening,
    }

    fs_err::tokio::create_dir_all(kept(EngineHome::User(home), Own::In(Subfolder::Session))).await?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_zirbana"))
        .args(["session", "serve", "--due", "2s", "--idle", "5s", "--home"])
        .arg(home)
        .env("HOME", home)
        .env("DOCKER_HOST", endpoint::docker_host()?)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let listening = async {
        let stdout = child.stdout.take().ok_or_else(|| io::Error::other("the session process opened no stdout"))?;
        let mut lines = FramedRead::new(stdout, codec());
        let line = time::timeout(Duration::from_secs(10), lines.next())
            .await
            .map_err(|source| io::Error::new(ErrorKind::TimedOut, source))?
            .transpose()
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::new(ErrorKind::UnexpectedEof, "the session process closed before serving"))?;
        let Started::Listening = answered(&line, &Id::Null).map_err(io::Error::other)?;
        Ok(())
    }
    .await;
    match listening {
        Ok(()) => Ok(child),
        Err(start) => match child.kill().await {
            Ok(()) => Err(start),
            Err(reap) => Err(io::Error::new(
                start.kind(),
                Failures(vec![Failure { subject: "start the session process".to_owned(), source: start }, Failure { subject: "reap the session process".to_owned(), source: reap }]),
            )),
        },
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
