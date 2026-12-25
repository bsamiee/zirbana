use core::error::Error;
use core::pin::pin;
use core::time::Duration;
use std::error::Report;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use futures::future::OptionFuture;
use jiff::Timestamp;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::process::Command;
use zirbana::app::process::Ready;
use zirbana::resource::Request;
use zirbana_docker::projects::Owner;
use zirbana_docker::projects::removal::Scope;
use zirbana_docker::{Docker, Project};
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::Lock;
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::server::{Exclusive, Policy, report_ready};
use zirbana_leases::{Client, LeaseError, LeaseKey, LeaseRequest};
use zirbana_postgres::docker::Fixture;

use crate::application::task::settle_interrupted;
use crate::development::checkouts::{discard_images, reclaimed};
use crate::development::{cleanup, fixtures, guest};
use crate::host::paths::{Directory, EngineHome, Location, SESSION_NAME};
use crate::host::{Engine, claimant, processors, released};
use crate::ownership::{NAMESPACE, home_identity, session};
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

pub(crate) async fn opened(home: &Path, engine: &Engine, key: &LeaseKey) -> Result<(Docker, Owner, Client<UnixStream>), DeploymentError> {
    let (user, lease) = (EngineHome::User(home), held(home, engine, key).await?);
    Ok((guest::connect(user).await?, session(user, &engine.version, key.as_ref())?, lease))
}

pub async fn attach(home: &Path, engine: &Engine, key: &LeaseKey, stream: impl AsyncRead + AsyncWrite + Unpin) -> Result<(), DeploymentError> {
    let (docker, owner, mut lease) = opened(home, engine, key).await?;
    let acquire = async |asked: LeaseRequest<Request>, _| fixtures::lease(&docker, home, &owner, asked).await;
    let decode = |bytes: &[u8]| zirbana::decoding::read(bytes).map_err(|error| error.path().to_string());
    let server = Exclusive { concurrency: processors(), .. };
    let outcome = server.serve(stream, key, lease.closed(), decode, acquire, async |fixture: &mut Fixture| fixture.release().await.map_err(DeploymentError::from)).await;
    let ended = outcome.result.map_err(|source| {
        let exchange = match source {
            LeaseError::LeaseLost(_) => Exchange::Hold,
            _ => Exchange::Fixture,
        };
        DeploymentError::Session { exchange, source }
    });
    DeploymentError::all(ended.err().into_iter().chain(outcome.unreleased.into_iter().map(|(_, _, failure)| failure)))
}

pub async fn serve(home: &Path, engine: &Engine, due: Duration, idle: Duration, reaper: bool, report: impl Write, shutdown: impl Future<Output = ()>) -> Result<(), DeploymentError> {
    let (folder, home, bound, within) = (home, EngineHome::User(home), processors(), Ready::within().into());
    let failed = |source| DeploymentError::Session { exchange: Exchange::Serve, source };
    let listening = async {
        let claim = endpoint(home, &engine.version).claim().map_err(failed)?;
        let (identity, docker) = (home_identity(home)?, guest::connect(home).await?);
        let (emptied, collected, info) = tokio::join!(docker.remove_scope(removable(&identity, engine, None), bound), cleanup::collect_sessions(Some(&docker), home, bound), docker.api().info());
        emptied?;
        collected.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "could not remove the objects of other engines' ended sessions"));
        Ok::<_, DeploymentError>((claim.bind().map_err(failed)?, docker, identity, info?.id))
    };
    let listening = listening.await;
    let reported = report_ready(report, listening.as_ref().map(|_| ()).map_err(|error| error as &dyn Error));
    let (listener, docker, identity, daemon) = listening?;
    reported.map_err(failed)?;
    let clean = async |key: &LeaseKey| {
        let holding = settled(folder, (&docker, daemon.as_deref()), key.as_ref()).await.unwrap_or_else(|failure| {
            tracing::warn!(%key, error = %Report::new(failure), "could not record what the session's tasks did");
            None
        });
        docker.remove_scope(removable(&identity, engine, Some(key.as_ref())), bound).await?;
        if let Some(holding) = holding {
            let discarded = discard_images(&docker, &Project::new(NAMESPACE, key.as_ref()), &holding, bound).await.map_err(DeploymentError::from);
            discarded.unwrap_or_else(|failure| tracing::warn!(%key, error = %Report::new(failure), "could not remove the session's images, which stay until `prune`"));
        }
        existing(fs_err::tokio::remove_file(fixtures::lock(home, &engine.version, key.as_ref())).await)?;
        tracing::info!(%key, "removed its objects");
        Ok::<_, DeploymentError>(())
    };
    let policy =
        Policy { grace: due, idle: Some(idle), cleanup_concurrency: bound, connection_timeout: Some(within), write_timeout: Some(within), shutdown_drain: Some(within), clean_on_shutdown: true, .. };
    let mut running = None;
    let mut reaping = pin!(async {
        let started = OptionFuture::from(reaper.then(|| docker.reaper(removable(&identity, engine, None)))).await?;
        let started = started
            .inspect_err(|refused| tracing::warn!(error = %Report::new(refused), "Docker runs no session reaper, so the objects of a killed session process stay until the next session or `prune`"))
            .ok()?;
        Some(running.insert(started).lost().await)
    });
    let stopped = async {
        tokio::select! {
            () = shutdown => (),
            Some(lost) = &mut reaping => tracing::warn!(error = %Report::new(lost), "the session reaper ended, so its sessions end with it"),
        }
    };
    let (outcome, guard) = listener.serve(policy, clean, stopped).await;
    let ended = match guard {
        Ok(_guard) => docker.remove_scope(removable(&identity, engine, None), bound).await.map_err(DeploymentError::from),
        Err(source) => Err(failed(source)),
    };
    DeploymentError::all(outcome.stop.err().map(failed).into_iter().chain(ended.err()))
}

async fn settled(home: &Path, (docker, daemon): (&Docker, Option<&str>), checkout: &str) -> Result<Option<Lock>, DeploymentError> {
    let Some((holding, claim)) = reclaimed(home, checkout, &claimant("end a session", Timestamp::now())).await? else { return Ok(None) };
    let settling = async {
        claim.state().checkout.as_ref().map_or(Ok(()), |held| held.require(daemon))?;
        settle_interrupted(docker, &claim, None, true).await
    };
    let settling = settling.await;
    released(claim, settling).await.map(|()| Some(holding))
}

fn removable<'scope>(home: &'scope str, engine: &'scope Engine, session: Option<&'scope str>) -> Scope<'scope> {
    Scope { namespace: const { &NAMESPACE }, home, engine: &engine.version, session, project: None }
}
