use core::error::Error;
use core::time::Duration;
use std::error::Report;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use futures::future::OptionFuture;
use jiff::Timestamp;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::process::Command;
use zirbana::app::process::Ready;
use zirbana::resource::Request;
use zirbana_docker::projects::Owner;
use zirbana_docker::projects::removal::{Reaper, Scope};
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::Lock;
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::server::{Exclusive, Policy, report_ready};
use zirbana_leases::{Client, LeaseError, LeaseKey, LeaseRequest};
use zirbana_postgres::docker::Fixture;

use crate::application::image::discard_unneeded;
use crate::application::task::settle_interrupted;
use crate::development::checkouts::reclaimed;
use crate::development::{cleanup, fixtures, guest};
use crate::host::paths::{Directory, EngineHome, Location, SESSION_NAME};
use crate::host::{Engine, Host, claimant, processors, released};
use crate::ownership::{NAMESPACE, home_identity};
use crate::{DeploymentError, Exchange};

// --- [VALUES] --------------------------------------------------------------------------

const SCOPE_BYTES: usize = 8;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Broker<'engine> {
    home: &'engine Path,
    engine: &'engine Engine,
    daemon: String,
    socket: PathBuf,
    scope: String,
}

impl<'engine> Broker<'engine> {
    pub async fn connect(home: &'engine Path, engine: &'engine Engine, docker: &Docker) -> Result<Self, DockerError> { Self::new(home, engine, docker, native(docker).await?) }

    pub(super) fn observed(home: &'engine Path, engine: &'engine Engine, docker: &Docker, daemon: &Daemon) -> Result<Self, DockerError> {
        Self::new(home, engine, docker, identity(daemon.info.id.clone())?)
    }

    fn new(home: &'engine Path, engine: &'engine Engine, docker: &Docker, daemon: String) -> Result<Self, DockerError> {
        let socket = docker.host().local_socket().ok_or_else(|| DockerError::Missing { subject: "local Docker socket".to_owned() })?;
        let socket = std::path::absolute(socket)?;
        let digest = Sha256::new().chain_update(&engine.version).chain_update([0]).chain_update(socket.as_os_str().as_encoded_bytes());
        let mut scope = prefix(&daemon);
        scope.push_str(&digest_prefix(digest));
        Ok(Self { home, engine, daemon, socket, scope })
    }

    fn require(&self, observed: &str) -> Result<(), DeploymentError> {
        (self.daemon == observed).ok_or_else(|| DeploymentError::Reported(format!("Docker socket `{}` now reaches daemon `{observed}`, expected `{}`", self.socket.display(), self.daemon)))
    }

    #[must_use]
    pub fn endpoint(&self) -> Endpoint { endpoint(EngineHome::User(self.home), &self.scope) }

    pub fn owner(&self, session: &str) -> std::io::Result<Owner> { Ok(Owner { home: home_identity(EngineHome::User(self.home))?, engine: self.scope.clone(), session: session.to_owned() }) }

    pub async fn hold(&self, key: &LeaseKey) -> Result<Client<UnixStream>, DeploymentError> {
        let home = EngineHome::User(self.home);
        let start = async |report: std::os::fd::OwnedFd| {
            fs_err::tokio::create_dir_all(home.path(Location::Directory(Directory::Logs))).await?;
            let log = fs_err::tokio::OpenOptions::new().create(true).append(true).open(home.path(Location::Log { name: SESSION_NAME })).await?.into_std().await.into_file();
            Command::new(&self.engine.path)
                .args(["internal", "leases", "--home"])
                .arg(self.home)
                .arg("--docker-socket")
                .arg(&self.socket)
                .arg("--daemon")
                .arg(&self.daemon)
                .stdin(Stdio::null())
                .stdout(report)
                .stderr(log)
                .spawn()
        };
        self.endpoint().hold_or_start(key, Ready::within().into(), start).await.map_err(|source| match source {
            LeaseError::Admission(source) => DeploymentError::Session { exchange: Exchange::Hold, source: *source },
            source => DeploymentError::Session { exchange: Exchange::Start, source },
        })
    }

    async fn remember(&self) -> std::io::Result<()> {
        let path = self.endpoint().socket.with_extension("docker");
        match fs_err::tokio::symlink(&self.socket, &path).await {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (fs_err::tokio::read_link(path).await? == self.socket).ok_or(error),
            result => result,
        }
    }

    fn removable<'scope>(&'scope self, home: &'scope str, session: Option<&'scope str>) -> Scope<'scope> { Scope { namespace: const { &NAMESPACE }, home, engine: &self.scope, session } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn endpoint(home: EngineHome<'_>, scope: &str) -> Endpoint {
    let path = home.path(Location::Directory(Directory::Session)).join(scope);
    Endpoint { socket: path.with_added_extension("sock"), session_lock: path.with_added_extension("lock"), socket_lock: path.with_added_extension("sock.lock") }
}

pub(super) fn prefix(daemon: &str) -> String { digest_prefix(Sha256::new().chain_update(daemon.as_bytes())) }

fn digest_prefix(hash: Sha256) -> String { hash.finalize().first_chunk::<SCOPE_BYTES>().map_or_else(String::new, hex::encode) }

pub(super) fn is_scope(name: &str) -> bool { hex::decode_to_slice(name, &mut [0; 2 * SCOPE_BYTES]).is_ok() }

fn identity(id: Option<String>) -> Result<String, DockerError> { id.filter(|id| !id.is_empty()).ok_or_else(|| DockerError::Missing { subject: "daemon ID".to_owned() }) }

pub(super) async fn native(docker: &Docker) -> Result<String, DockerError> { identity(docker.clone().with_request_timeout(Ready::within().into()).api().info().await?.id) }

pub(super) async fn opened(host: &Host, key: &LeaseKey) -> Result<(Docker, Owner, Client<UnixStream>), DeploymentError> {
    let docker = Docker::connect(guest::host(EngineHome::User(&host.home))?)?;
    let broker = Broker::connect(&host.home, &host.engine, &docker).await?;
    let owner = broker.owner(key.as_ref())?;
    let lease = broker.hold(key).await?;
    Ok((docker, owner, lease))
}

pub async fn attach(host: &Host, key: &LeaseKey, stream: impl AsyncRead + AsyncWrite + Unpin) -> Result<(), DeploymentError> {
    let (docker, owner, mut lease) = opened(host, key).await?;
    let acquire = async |asked: LeaseRequest<Request>| fixtures::lease(&docker, host, &owner, asked).await;
    let decode = |bytes: &[u8]| zirbana::decoding::read(bytes).map_err(|error| error.path().to_string());
    let (served, unreleased) =
        Exclusive { concurrency: processors(), .. }.serve(stream, key, lease.closed(), decode, acquire, async |fixture: &mut Fixture| fixture.release().await.map_err(DeploymentError::from)).await;
    let ended = served.map_err(|source| {
        let exchange = match source {
            LeaseError::LeaseLost(_) => Exchange::Hold,
            _ => Exchange::Fixture,
        };
        DeploymentError::Session { exchange, source }
    });
    let ended = DeploymentError::all(ended.err().into_iter().chain(unreleased.into_iter().map(|(_, failure)| failure)));
    docker.finished().await;
    ended
}

pub async fn serve(
    home: &Path,
    engine: &Engine,
    (socket, expected): (PathBuf, String),
    (due, idle): (Duration, Duration),
    reaper: bool,
    report: impl Write,
    shutdown: impl Future<Output = ()>,
) -> Result<(), DeploymentError> {
    let (bound, within) = (processors(), Ready::within().into());
    let failed = |source| DeploymentError::Session { exchange: Exchange::Serve, source };
    let listening = async {
        let docker = Docker::connect(zirbana_docker::Host::socket(&socket))?;
        let broker = Broker::new(home, engine, &docker, expected)?;
        broker.require(&native(&docker).await?)?;
        let claim = broker.endpoint().claim().map_err(failed)?;
        broker.remember().await?;
        let identity = home_identity(EngineHome::User(home))?;
        let scope = broker.removable(&identity, None);
        let other = cleanup::collect_sessions([(&broker.daemon, &docker)], EngineHome::User(home), bound);
        let (emptied, collected) = tokio::join!(docker.remove_scope(scope, bound), other);
        emptied?;
        collected.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "could not remove the objects of other engines' ended sessions"));
        let running = OptionFuture::from(reaper.then(|| docker.reaper(scope))).await.and_then(|result| {
            result
                .inspect_err(
                    |refused| tracing::warn!(error = %Report::new(refused), "Docker runs no session reaper, so the objects of a killed session process stay until the next session or `prune`"),
                )
                .ok()
        });
        Ok::<_, DeploymentError>((claim.bind().map_err(failed)?, docker, broker, identity, running))
    };
    let listening = listening.await;
    let reported = report_ready(report, listening.as_ref().map(|_| ()).map_err(|error| error as &dyn Error));
    let (listener, docker, broker, identity, mut running) = listening?;
    reported.map_err(failed)?;
    let home = EngineHome::User(home);
    let clean = async |key: &LeaseKey| {
        broker.require(&native(&docker).await?)?;
        let holding = settled(&broker, &docker, key.as_ref()).await.unwrap_or_else(|failure| {
            tracing::warn!(%key, error = %Report::new(failure), "could not record what the session's tasks did");
            None
        });
        docker.remove_scope(broker.removable(&identity, Some(key.as_ref())), bound).await?;
        let discard = holding.map(async |_holding| {
            let discarded = discard_unneeded(&docker, &Project::new(NAMESPACE, key.as_ref()), &[], &[], true, bound).await;
            discarded.unwrap_or_else(|failure| tracing::warn!(%key, error = %Report::new(failure), "could not remove the session's images, which stay until `prune`"));
        });
        _ = OptionFuture::from(discard).await;
        existing(fs_err::tokio::remove_file(fixtures::lock(home, &broker.scope, key.as_ref())).await)?;
        tracing::info!(%key, "removed its objects");
        Ok::<_, DeploymentError>(())
    };
    let policy =
        Policy { grace: due, idle: Some(idle), cleanup_concurrency: bound, connection_timeout: Some(within), write_timeout: Some(within), shutdown_drain: Some(within), clean_on_shutdown: true, .. };
    let stopped = async {
        tokio::select! {
            () = shutdown => (),
            Some(lost) = OptionFuture::from(running.as_mut().map(Reaper::lost)) => tracing::warn!(error = %Report::new(lost), "the session reaper ended, so its sessions end with it"),
        }
    };
    let (outcome, _claim) = listener.serve(policy, clean, stopped).await;
    let ended = async {
        broker.require(&native(&docker).await?)?;
        docker.remove_scope(broker.removable(&identity, None), bound).await?;
        existing(fs_err::tokio::remove_file(broker.endpoint().socket.with_extension("docker")).await)?;
        Ok::<_, DeploymentError>(())
    }
    .await;
    DeploymentError::all(outcome.stop.err().map(failed).into_iter().chain(outcome.failed_cleanups.into_values()).chain(ended.err()))
}

async fn settled(broker: &Broker<'_>, docker: &Docker, checkout: &str) -> Result<Option<Lock>, DeploymentError> {
    let home = EngineHome::User(broker.home);
    let Some((holding, claim)) = reclaimed(home, checkout, &claimant("end a session", Timestamp::now())).await? else { return Ok(None) };
    let settling = async {
        let bound = claim.state().checkout.as_ref().and_then(|held| held.docker.as_ref()).is_none_or(|held| held.daemon == broker.daemon && held.socket == broker.socket);
        OptionFuture::from(bound.then(|| settle_interrupted(docker, &claim, None, true))).await.transpose()?;
        Ok::<_, DeploymentError>(bound)
    };
    let settling = settling.await;
    released(claim, settling).await.map(|current| current.then_some(holding))
}
