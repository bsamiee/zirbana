use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, Write};
use std::os::unix::process::parent_id;
use std::path::Path;
use std::process::Stdio;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::ExposeSecret;
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync::OnceCell;
use zirbana_docker::endpoint::local;
use zirbana_docker::project::SessionHome;
use zirbana_docker::sweep::removed;
use zirbana_document::host::SYSTEM;
use zirbana_document::host::paths::{Directory, EngineHome, Location, SESSION_NAME};
use zirbana_document::process::Ready;
use zirbana_document::service::Request;
use zirbana_session::endpoint::Endpoint;
use zirbana_session::server::{Policy, Readiness};
use zirbana_session::{Client, Label, fixture};

use crate::{DeploymentError, Exchange};
use crate::fixture::{Lease, source_root};
use crate::host::processors;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// --- [OPERATIONS] ----------------------------------------------------------------------

fn endpoint(home: EngineHome<'_>) -> Endpoint {
    Endpoint {
        socket: home.path(Location::Socket { version: VERSION }),
        session_lock: home.path(Location::SessionLock { version: VERSION }),
        socket_lock: home.path(Location::SocketLock { version: VERSION }),
    }
}

pub async fn held(home: &Path, engine: &Path, label: &Label) -> Result<Client<UnixStream>, DeploymentError> {
    let user = EngineHome::User(home);
    let start = async |report: std::os::fd::OwnedFd| {
        fs_err::tokio::create_dir_all(user.path(Location::Directory(Directory::Logs))).await?;
        let log = fs_err::tokio::OpenOptions::new().create(true).append(true).open(user.path(Location::Log { name: SESSION_NAME })).await?.into_std().await.into_file();
        Command::new(engine).args(["session", "serve", "--home"]).arg(home).stdin(Stdio::null()).stdout(report).stderr(log).spawn()
    };
    endpoint(user).hold_or_start(label, Ready::within().into(), start).await.map_err(|source| match source {
        zirbana_session::SessionError::Admission(source) => DeploymentError::Session { exchange: Exchange::Hold, source: *source },
        source => DeploymentError::Session { exchange: Exchange::Start, source },
    })
}

pub async fn attach(home: &Path, engine: &Path, stream: impl AsyncRead + AsyncWrite + Unpin) -> Result<(), Failure> {
    let caller = Pid::from_u32(parent_id());
    let unlisted = |pid: Pid, source| Failure::Process { pid: pid.as_u32(), source };
    let mut system = System::new().map_err(|source| unlisted(caller, Some(source)))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[caller]), false, ProcessRefreshKind::nothing());
    let runner = system.process(caller).and_then(Process::parent).ok_or_else(|| unlisted(caller, None))?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[caller, runner]), true, ProcessRefreshKind::nothing());
    (system.process(caller).and_then(Process::parent) == Some(runner)).ok_or_else(|| unlisted(caller, None))?;
    let start = system.process(runner).map(Process::start_time).filter(|&start| start > 0).ok_or_else(|| unlisted(runner, None))?;
    let namespace = cfg_select! {
        target_os = "linux" => Some(
            fs_err::metadata(format!("/proc/{runner}/ns/pid"))
                .map(|held| std::os::unix::fs::MetadataExt::ino(&held))
                .map_err(Failure::Namespace)?,
        ),
        _ => None,
    };
    let label = Label::from(zirbana_session::Process { pid: runner.as_u32(), started_at: start, group: rustix::process::getpgrp().as_raw_pid().cast_unsigned(), pid_namespace: namespace });
    let mut session = held(home, engine, &label).await?;
    let host = EngineHome::User(home);
    let docker = local(SYSTEM, host).await.map_err(DeploymentError::from)?.ok_or_else(|| DeploymentError::from(zirbana_docker::endpoint::stopped(SYSTEM, host)))?;
    let root = OnceCell::new();
    let bound = processors()?;
    let acquire = async |asked: fixture::Acquisition<Request>| {
        let root = match &asked.request {
            Request::Postgres(postgres) if postgres.structure.is_some() => root.get_or_try_init(|| source_root(home)).await?.as_path(),
            _ => Path::new("."),
        };
        let (lease, values) = Box::pin(Lease::acquire(&docker, home, &label, root, asked, bound)).await?;
        Ok::<_, DeploymentError>((lease, values.into_iter().map(|(key, value)| (key.to_string(), value.expose_secret().to_owned())).collect::<BTreeMap<_, _>>()))
    };
    let decode = |bytes: &[u8]| zirbana_document::wire::read(bytes).map_err(|error| error.path().to_string());
    let relay = fixture::Relay { concurrency: bound, .. };
    let outcome = relay.run_with(stream, &label, session.closed(), decode, acquire, Lease::release).await;
    let result = outcome.result.map_err(|source| {
        let exchange = match source {
            zirbana_session::SessionError::LeaseLost(_) => Exchange::Hold,
            _ => Exchange::Fixture,
        };
        Failure::Deployment(DeploymentError::Session { exchange, source })
    });
    let mut failed = outcome.failed_requests;
    failed.sort_by(|(first, _), (second, _)| first.cmp(second));
    let mut unreleased = outcome.unreleased;
    unreleased.sort_by_key(|(handle, _, _)| *handle);
    settled(result, failed.into_iter().map(|(_, failure)| failure).chain(unreleased.into_iter().map(|(_, _, failure)| failure)))
}

pub async fn serve(home: &Path, due: Duration, idle: Duration, report: impl Write, shutdown: impl Future<Output = ()>) -> Result<(), Failure> {
    let home = EngineHome::User(home);
    let report = Readiness::new(report);
    let listening = async {
        let claim = endpoint(home).claim()?;
        let bound = processors()?;
        let owner = SessionHome::new(home).map_err(DeploymentError::from)?;
        let docker = local(SYSTEM, home).await.map_err(DeploymentError::from)?.ok_or_else(|| DeploymentError::from(zirbana_docker::endpoint::stopped(SYSTEM, home)))?;
        removed(&docker, &owner, None, bound).await.map_err(DeploymentError::from)?;
        Ok::<_, Failure>((claim.bind()?, docker, owner, bound))
    };
    let (listener, docker, owner, bound) = match listening.await {
        Ok(ready) => ready,
        Err(error) => {
            report.failed(&error).unwrap_or_else(|source| tracing::warn!(error = %Report::new(source), "could not report the session startup failure"));
            return Err(error);
        }
    };
    report.listening()?;
    let clean = async |label: &Label| removed(&docker, &owner, Some(label.as_ref()), bound).await.map_err(DeploymentError::from).inspect(|()| tracing::info!(%label, "removed its objects"));
    let transfer = Ready::within().into();
    let policy = Policy { grace: due, idle: Some(idle), cleanup_concurrency: bound, connection_timeout: Some(transfer), write_timeout: Some(transfer), .. };
    let (outcome, guard) = listener.serve(policy, clean, shutdown).await;
    let stop = outcome.stop.map(drop).map_err(Failure::from);
    match guard {
        Ok(_guard) => {
            let reaped = removed(&docker, &owner, None, bound).await;
            settled(stop, outcome.failed_cleanups.into_iter().map(|(_, error)| error).chain(reaped.err().map(DeploymentError::from)))
        }
        Err(source) if stop.is_ok() && outcome.failed_cleanups.is_empty() => Err(Failure::Endpoint(source)),
        Err(source) => settled(stop, outcome.failed_cleanups.into_iter().map(|(_, error)| error).chain([DeploymentError::Session { exchange: Exchange::Hold, source }])),
    }
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error("could not read the caller's PID namespace")]
    Namespace(#[source] io::Error),
    #[error("could not read the process table for process {pid}, its parent, and its start")]
    Process { pid: u32, source: Option<sysinfo::Error> },
    #[error("{}", operation_report(preceding.as_deref(), failures))]
    Operations { preceding: Option<Box<Self>>, failures: NEVec<DeploymentError> },
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
    #[error(transparent)]
    Endpoint(#[from] zirbana_session::SessionError),
}

impl From<Failure> for sysexits::ExitCode {
    fn from(value: Failure) -> Self {
        match value {
            Failure::Namespace(source) => source.into(),
            Failure::Endpoint(zirbana_session::SessionError::Locked { .. }) => Self::TempFail,
            Failure::Endpoint(_) => Self::Protocol,
            Failure::Process { .. } => Self::OsErr,
            Failure::Operations { preceding: Some(error), .. } => (*error).into(),
            Failure::Operations { preceding: None, failures } => failures.into_nonempty_iter().next().0.into(),
            Failure::Deployment(error) => error.into(),
        }
    }
}

fn operation_report<'report>(prior: Option<&'report Failure>, failures: &'report NEVec<DeploymentError>) -> impl core::fmt::Display + 'report {
    core::fmt::from_fn(move |writer| {
        let errors = prior.into_iter().map(|error| Report::new(error).to_string()).chain(failures.iter().map(|error| Report::new(error).to_string()));
        write!(writer, "{}", errors.format("\n"))
    })
}

fn settled(outcome: Result<(), Failure>, failures: impl IntoIterator<Item = DeploymentError>) -> Result<(), Failure> {
    match NEVec::try_from_vec(failures.into_iter().collect()) {
        Some(failures) => Err(Failure::Operations { preceding: outcome.err().map(Box::new), failures }),
        None => outcome,
    }
}
