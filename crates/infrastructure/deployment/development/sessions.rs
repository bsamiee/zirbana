use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use futures::future::OptionFuture;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync::OnceCell;
use zirbana::app::process::Ready;
use zirbana::literal;
use zirbana::reference::LOCAL;
use zirbana::resource::Request;
use zirbana_docker::Docker;
use zirbana_docker::projects::removal::Scope;
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::server::{Exclusive, Policy, report_ready};
use zirbana_leases::{Client, LeaseError, LeaseKey, LeaseRequest, Process};
use zirbana_postgres::docker::Fixture;

use crate::application::task::settle_interrupted;
use crate::development::fixtures::{connection, lease as lease_fixture, source_root};
use crate::development::{cleanup, guest};
use crate::host::paths::{Directory, EngineHome, Location, SESSION_NAME};
use crate::host::{Engine, claimant, processors, released};
use crate::ownership::{NAMESPACE, home_identity, session};
use crate::state::ClaimStore;
use crate::{DeploymentError, Exchange};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn endpoint(home: EngineHome<'_>, version: &str) -> Endpoint {
    Endpoint { socket: home.path(Location::Socket { version }), session_lock: home.path(Location::SessionLock { version }), socket_lock: home.path(Location::SocketLock { version }) }
}

pub async fn held(home: &Path, engine: &Engine, key: &LeaseKey) -> Result<Client<UnixStream>, DeploymentError> {
    let user = EngineHome::User(home);
    let start = async |report: std::os::fd::OwnedFd| {
        fs_err::tokio::create_dir_all(user.path(Location::Directory(Directory::Logs))).await?;
        let log = fs_err::tokio::OpenOptions::new().create(true).append(true).open(user.path(Location::Log { name: SESSION_NAME })).await?.into_std().await.into_file();
        Command::new(&engine.path).args(["internal", "leases", "--home"]).arg(home).stdin(Stdio::null()).stdout(report).stderr(log).spawn()
    };
    endpoint(user, &engine.version).hold_or_start(key, Ready::within().into(), start).await.map_err(|source| match source {
        LeaseError::Admission(source) => DeploymentError::Session { exchange: Exchange::Hold, source: *source },
        source => DeploymentError::Session { exchange: Exchange::Start, source },
    })
}

pub async fn attach(home: &Path, engine: &Engine, holder: Process, stream: impl AsyncRead + AsyncWrite + Unpin) -> Result<(), DeploymentError> {
    let key = LeaseKey::from(holder);
    let mut lease = held(home, engine, &key).await?;
    let host = EngineHome::User(home);
    let docker = guest::connect(host).await?;
    let root = OnceCell::new();
    let (bound, owner) = (processors(), session(host, &engine.version, key.as_ref())?);
    let acquire = async |asked: LeaseRequest<Request>, _| {
        let root = match &asked.request {
            Request::Postgres(postgres) if postgres.structure.is_some() => root.get_or_try_init(|| source_root(home)).await?.as_path(),
            _ => Path::new("."),
        };
        let fixture = lease_fixture(&docker, host, &owner, root, asked).await?;
        let values = connection(&fixture)?;
        Ok::<_, DeploymentError>((fixture, values.into_iter().map(|(name, value)| (name.to_string(), value.expose_secret().to_owned())).collect::<BTreeMap<_, _>>()))
    };
    let decode = |bytes: &[u8]| zirbana::decoding::read(bytes).map_err(|error| error.path().to_string());
    let server = Exclusive { concurrency: bound, .. };
    let outcome = server.serve(stream, &key, lease.closed(), decode, acquire, async |fixture: &mut Fixture| fixture.release().await.map_err(DeploymentError::from)).await;
    let ended = outcome.result.map_err(|source| {
        let exchange = match source {
            LeaseError::LeaseLost(_) => Exchange::Hold,
            _ => Exchange::Fixture,
        };
        DeploymentError::Session { exchange, source }
    });
    DeploymentError::all(ended.err().into_iter().chain(outcome.unreleased.into_iter().map(|(_, _, failure)| failure)))
}

pub async fn serve(home: &Path, engine: &Engine, due: Duration, idle: Duration, reaper: bool, mut report: impl Write, shutdown: impl Future<Output = ()>) -> Result<(), DeploymentError> {
    let (folder, home) = (home, EngineHome::User(home));
    let failed = |source| DeploymentError::Session { exchange: Exchange::Serve, source };
    let listening = async {
        let claim = endpoint(home, &engine.version).claim().map_err(failed)?;
        let (bound, identity, docker) = (processors(), home_identity(home)?, guest::connect(home).await?);
        docker.remove_scope(removable(&identity, engine, None), bound).await?;
        cleanup::collect_sessions(Some(&docker), home, bound)
            .await
            .unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "could not remove the objects of other engines' ended sessions"));
        Ok::<_, DeploymentError>((claim.bind().map_err(failed)?, docker, identity, bound))
    };
    let (listener, docker, identity, bound) = match listening.await {
        Ok(ready) => ready,
        Err(error) => {
            report_ready(&mut report, Err(&error)).unwrap_or_else(|source| tracing::warn!(error = %Report::new(source), "could not report the session startup failure"));
            return Err(error);
        }
    };
    report_ready(report, Ok(())).map_err(failed)?;
    let clean = async |key: &LeaseKey| {
        settled(folder, &docker, key.as_ref()).await.unwrap_or_else(|failure| tracing::warn!(%key, error = %Report::new(failure), "could not record what the session's tasks did"));
        docker.remove_scope(removable(&identity, engine, Some(key.as_ref())), bound).await.map_err(DeploymentError::from).inspect(|()| tracing::info!(%key, "removed its objects"))
    };
    let transfer = Ready::within().into();
    let policy = Policy { grace: due, idle: Some(idle), cleanup_concurrency: bound, connection_timeout: Some(transfer), write_timeout: Some(transfer), .. };
    let reaping = async {
        let started = OptionFuture::from(reaper.then(|| docker.reaper(removable(&identity, engine, None)))).await?;
        let running = started
            .inspect_err(|refused| tracing::warn!(error = %Report::new(refused), "Docker runs no session reaper, so the objects of a killed session process stay until the next session or `prune`"))
            .ok()?;
        Some(running.lost().await)
    };
    let stopped = async {
        tokio::select! {
            () = shutdown => (),
            Some(lost) = reaping => tracing::warn!(error = %Report::new(lost), "the session reaper ended, so its sessions end with it"),
        }
    };
    let (outcome, guard) = listener.serve(policy, clean, stopped).await;
    let ended = match guard {
        Ok(_guard) => docker.remove_scope(removable(&identity, engine, None), bound).await.map_err(DeploymentError::from),
        Err(source) => Err(failed(source)),
    };
    DeploymentError::all(outcome.stop.err().map(failed).into_iter().chain(outcome.failed_cleanups.into_values()).chain(ended.err()))
}

async fn settled(home: &Path, docker: &Docker, checkout: &str) -> Result<(), DeploymentError> {
    if !fs_err::tokio::try_exists(EngineHome::User(home).path(Location::Checkout { project: checkout })).await? {
        return Ok(());
    }
    let claim = ClaimStore::checkout(home, checkout).open(&literal!(Name, LOCAL), zirbana_state::Scope::everything(), &claimant("end a session", Timestamp::now())).await?;
    let settling = settle_interrupted(docker, &claim, None, true).await;
    released(claim, settling).await
}

fn removable<'scope>(home: &'scope str, engine: &'scope Engine, session: Option<&'scope str>) -> Scope<'scope> {
    Scope { namespace: const { &NAMESPACE }, home, engine: &engine.version, session, project: None }
}
