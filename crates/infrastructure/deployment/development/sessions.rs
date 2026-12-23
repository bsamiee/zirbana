use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Stdio;

use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::ExposeSecret;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync::OnceCell;
use zirbana::app::process::Ready;
use zirbana::host::paths::{Directory, EngineHome, Location, SESSION_NAME};
use zirbana::resource::Request;
use zirbana_docker::projects::removal::Scope;
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::server::{Exclusive, Policy, Readiness};
use zirbana_leases::{Client, LeaseKey, LeaseRequest, Process};

use crate::development::fixtures::{Lease, source_root};
use crate::development::guest;
use crate::host::processors;
use crate::ownership::{NAMESPACE, home_identity};
use crate::{DeploymentError, Exchange};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn version(engine: &Path) -> io::Result<String> {
    let development = cfg!(debug_assertions).then(|| fs_err::metadata(engine)).transpose()?;
    Ok(development.map_or_else(|| VERSION.to_owned(), |file| format!("{VERSION}+{:x}.{:x}.{:x}", file.ino(), file.mtime(), file.mtime_nsec())))
}

pub(crate) fn endpoint(home: EngineHome<'_>, version: &str) -> Endpoint {
    Endpoint { socket: home.path(Location::Socket { version }), session_lock: home.path(Location::SessionLock { version }), socket_lock: home.path(Location::SocketLock { version }) }
}

pub async fn held(home: &Path, engine: &Path, key: &LeaseKey) -> Result<Client<UnixStream>, DeploymentError> {
    let user = EngineHome::User(home);
    let start = async |report: std::os::fd::OwnedFd| {
        fs_err::tokio::create_dir_all(user.path(Location::Directory(Directory::Logs))).await?;
        let log = fs_err::tokio::OpenOptions::new().create(true).append(true).open(user.path(Location::Log { name: SESSION_NAME })).await?.into_std().await.into_file();
        Command::new(engine).args(["internal", "leases", "--home"]).arg(home).stdin(Stdio::null()).stdout(report).stderr(log).spawn()
    };
    endpoint(user, &version(engine)?).hold_or_start(key, Ready::within().into(), start).await.map_err(|source| match source {
        zirbana_leases::LeaseError::Admission(source) => DeploymentError::Session { exchange: Exchange::Hold, source: *source },
        source => DeploymentError::Session { exchange: Exchange::Start, source },
    })
}

pub async fn attach(home: &Path, engine: &Path, holder: Process, stream: impl AsyncRead + AsyncWrite + Unpin) -> Result<(), Failure> {
    let key = LeaseKey::from(holder);
    let mut session = held(home, engine, &key).await?;
    let host = EngineHome::User(home);
    let docker = guest::connect(host).await.map_err(DeploymentError::from)?.ok_or_else(|| DeploymentError::from(guest::stopped(host)))?;
    let root = OnceCell::new();
    let (bound, version) = (processors()?, version(engine).map_err(DeploymentError::from)?);
    let acquire = async |asked: LeaseRequest<Request>, _| {
        let root = match &asked.request {
            Request::Postgres(postgres) if postgres.structure.is_some() => root.get_or_try_init(|| source_root(home)).await?.as_path(),
            _ => Path::new("."),
        };
        let (lease, values) = Box::pin(Lease::acquire(&docker, (home, &version), &key, root, asked, bound)).await?;
        Ok::<_, DeploymentError>((lease, values.into_iter().map(|(name, value)| (name.to_string(), value.expose_secret().to_owned())).collect::<BTreeMap<_, _>>()))
    };
    let decode = |bytes: &[u8]| zirbana::decoding::read(bytes).map_err(|error| error.path().to_string());
    let server = Exclusive { concurrency: bound, .. };
    let outcome = server.serve(stream, &key, session.closed(), decode, acquire, Lease::release).await;
    let result = outcome.result.map_err(|source| {
        let exchange = match source {
            zirbana_leases::LeaseError::LeaseLost(_) => Exchange::Hold,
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
        let version = std::env::current_exe().and_then(|engine| version(&engine)).map_err(DeploymentError::from)?;
        let claim = endpoint(home, &version).claim()?;
        let bound = processors()?;
        let identity = home_identity(home).map_err(DeploymentError::from)?;
        let docker = guest::connect(home).await.map_err(DeploymentError::from)?.ok_or_else(|| DeploymentError::from(guest::stopped(home)))?;
        docker.remove_scope(removable(&identity, &version, None), bound).await.map_err(DeploymentError::from)?;
        Ok::<_, Failure>((claim.bind()?, docker, (identity, version), bound))
    };
    let (listener, docker, (identity, version), bound) = match listening.await {
        Ok(ready) => ready,
        Err(error) => {
            report.failed(&error).unwrap_or_else(|source| tracing::warn!(error = %Report::new(source), "could not report the session startup failure"));
            return Err(error);
        }
    };
    report.listening()?;
    let clean = async |key: &LeaseKey| {
        docker.remove_scope(removable(&identity, &version, Some(key.as_ref())), bound).await.map_err(DeploymentError::from).inspect(|()| tracing::info!(%key, "removed its objects"))
    };
    let transfer = Ready::within().into();
    let policy = Policy { grace: due, idle: Some(idle), cleanup_concurrency: bound, connection_timeout: Some(transfer), write_timeout: Some(transfer), .. };
    let (outcome, guard) = listener.serve(policy, clean, shutdown).await;
    let stop = outcome.stop.map(drop).map_err(Failure::from);
    match guard {
        Ok(_guard) => {
            let reaped = docker.remove_scope(removable(&identity, &version, None), bound).await;
            settled(stop, outcome.failed_cleanups.into_iter().map(|(_, error)| error).chain(reaped.err().map(DeploymentError::from)))
        }
        Err(source) if stop.is_ok() && outcome.failed_cleanups.is_empty() => Err(Failure::Endpoint(source)),
        Err(source) => settled(stop, outcome.failed_cleanups.into_iter().map(|(_, error)| error).chain([DeploymentError::Session { exchange: Exchange::Hold, source }])),
    }
}

const fn removable<'scope>(home: &'scope str, engine: &'scope str, session: Option<&'scope str>) -> Scope<'scope> { Scope { namespace: const { &NAMESPACE }, home, engine, session, project: None } }

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error("{}", operation_report(preceding.as_deref(), failures))]
    Operations { preceding: Option<Box<Self>>, failures: NEVec<DeploymentError> },
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
    #[error(transparent)]
    Endpoint(#[from] zirbana_leases::LeaseError),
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
