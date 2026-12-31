use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use bollard::models::ContainerSummary;
use futures::future::{OptionFuture, join, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;
use zirbana::app::process::Ready;
use zirbana::reference::Address;
use zirbana_docker::projects::removal::{Reaper, Scope};
use zirbana_docker::relay::Relay;
use zirbana_docker::{Daemon, Docker, DockerError, Label, Owner, Project, ProjectClient};
use zirbana_filesystem::locks::{Access, Lock, LockFile};
use zirbana_filesystem::{entries, existing};
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::pool::{Drain, Member, Occupancy, Pool, Shared};
use zirbana_leases::server::{Broker, Lent, Offer, Resource, Unreleased, report_failure};
use zirbana_leases::{Client, Held, LeaseError, Refusal};
use zirbana_reverse_proxy::tcp::Upstream;
use zirbana_telemetry::TelemetryStore;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::{Forwarding, TelemetryServer};

use crate::definition::values::Connections;
use crate::development::addresses::{Listener, Routes, Started};
use crate::development::checkouts::enter;
use crate::development::cleanup::discard_builds;
use crate::development::fixtures::servers::Servers;
use crate::development::fixtures::{Fixture, ResourceRequest, ServerAction};
use crate::development::settings::Settings;
use crate::development::telemetry::{Receiver, Recording, SessionValues};
use crate::errors::class::Classified;
use crate::host::engine::Engine;
use crate::host::ownership::{Component, NAMESPACE, TELEMETRY_ALIAS, home_identity, labelled};
use crate::host::paths::{EngineHome, Location, SESSION_NAME};
use crate::host::{Host, boxed, claimant, processors};
use crate::state::ClaimStore;
use crate::state::checkouts::{CheckoutDocker, Records, Writers};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKey {
    Checkout(String),
    App(String),
    Fixtures,
}

impl SessionKey {
    pub(super) fn of(project: &Project) -> Self {
        match project.external_network {
            Some(_) => Self::App(project.name.clone()),
            None => Self::Checkout(project.name.clone()),
        }
    }

    pub(super) fn name(&self) -> &str {
        match self {
            Self::Checkout(project) | Self::App(project) => project,
            Self::Fixtures => "fixtures",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub struct ComponentKey {
    pub session: SessionKey,
    pub component: Address,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub struct RelayRequest {
    pub folder: Option<String>,
    pub alias: String,
    pub port: NonZero<u16>,
    pub target: SocketAddr,
}

impl RelayRequest {
    async fn open(self, docker: &ProjectClient) -> Result<Relay, DockerError> {
        let network = Project { folder: self.folder, ..docker.project.clone() }.network();
        match docker.network(&network.name).await? {
            Some(_) => (),
            None => drop(docker.ensure_network(network).await?),
        }
        let relay = Box::pin(docker.relay(self.port, self.target)).await?;
        relay.answer_to(&self.alias).await.map(|()| relay)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseRequest {
    Session(SessionKey),
    Component(ComponentKey),
    Listener { workload: ComponentKey, port: Option<NonZero<u16>> },
    Relay { session: SessionKey, relay: RelayRequest },
    Substitute { process: ComponentKey, relay: Option<RelayRequest> },
    Pause(Writers),
    Fixture(ResourceRequest),
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct ResourceValues {
    pub(super) connections: Connections,
    pub(super) session: SessionValues,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Status {
    pub sessions: Vec<(SessionKey, Occupancy)>,
    pub substituted: BTreeSet<ComponentKey>,
}

// --- [SCOPES]

#[derive(Debug, Clone)]
pub(super) struct SessionScope<'home> {
    home: EngineHome<'home>,
    identity: String,
    name: String,
}

impl<'home> SessionScope<'home> {
    const BYTES: usize = 8;

    fn digest(hash: Sha256) -> String { hex::encode(&hash.finalize().0[..Self::BYTES]) }

    fn prefix(daemon: &str) -> String { Self::digest(Sha256::new().chain_update(daemon)) }

    fn new(home: EngineHome<'home>, engine: &Engine, CheckoutDocker { daemon, socket }: &CheckoutDocker) -> io::Result<Self> {
        let own = Sha256::new().chain_update(&engine.version).chain_update([0]).chain_update(socket.as_os_str().as_encoded_bytes());
        Ok(Self { home, identity: home_identity(home)?, name: format!("{}{}", Self::prefix(daemon), Self::digest(own)) })
    }

    fn parse(home: EngineHome<'home>, identity: &str, name: &str) -> Option<Self> {
        hex::decode_to_slice(name, &mut [0; 2 * Self::BYTES]).ok()?;
        Some(Self { home, identity: identity.to_owned(), name: name.to_owned() })
    }

    async fn recorded(home: EngineHome<'home>) -> io::Result<Vec<Self>> {
        let (identity, files) = (home_identity(home)?, entries(home.path(Location::Sessions)).await?);
        let names = files.iter().filter(|(path, _)| path.extension().is_some_and(|kind| kind == "sock" || kind == "docker")).filter_map(|(path, _)| path.file_stem()?.to_str());
        Ok(names.unique().filter_map(|name| Self::parse(home, &identity, name)).collect())
    }

    // --- [FILES]

    fn path(&self, kind: &str) -> PathBuf { self.home.path(Location::Sessions).join(format!("{}.{kind}", self.name)) }

    fn endpoint(&self) -> Endpoint { Endpoint { socket: self.path("sock") } }

    async fn remember(&self, docker: &Path) -> io::Result<()> {
        let recorded = fs_err::tokio::symlink(docker, self.path("docker")).await;
        recorded.or_else(|error| (error.kind() == io::ErrorKind::AlreadyExists).ok_or(error))
    }

    pub(super) async fn docker_sockets(home: EngineHome<'home>) -> io::Result<BTreeSet<PathBuf>> {
        let reading = Self::recorded(home).await?.into_iter().map(async |scope| existing(fs_err::tokio::read_link(scope.path("docker")).await));
        join_all(reading).await.into_iter().filter_map(Result::transpose).collect()
    }

    // --- [REMOVAL]

    fn objects<'scope>(&'scope self, session: Option<&'scope str>) -> Scope<'scope> { Scope { namespace: const { &NAMESPACE }, home: &self.identity, engine: &self.name, session } }

    async fn discard_app(&self, docker: &Docker, app: &str) -> Result<(), DeploymentError> {
        discard_builds(&docker.project(&Project::new(NAMESPACE, app), processors()), self.home).await?;
        existing(fs_err::tokio::remove_dir_all(self.home.path(Location::Checkout { project: app })).await)?;
        Ok(existing(fs_err::tokio::remove_dir(self.path("apps").join(app)).await).map(drop)?)
    }

    async fn discard_apps(&self, docker: &Docker) -> Result<(), DeploymentError> {
        let recorded = entries(self.path("apps")).await?;
        let discarding = recorded.iter().filter_map(|(path, _)| path.file_name()?.to_str()).map(|app| self.discard_app(docker, app));
        DeploymentError::all(join_all(discarding).await.into_iter().filter_map(Result::err))
    }

    async fn clear(&self, docker: &Docker) -> Result<(), DeploymentError> {
        docker.remove_scope(self.objects(None), processors()).await?;
        self.discard_apps(docker).await?;
        Ok(existing(fs_err::tokio::remove_file(self.path("docker")).await).map(drop)?)
    }

    pub(super) async fn clear_ended(home: EngineHome<'home>, engines: &BTreeMap<String, Docker>) -> Result<(), DeploymentError> {
        let identity = home_identity(home)?;
        let listing = join_all(engines.values().map(|docker| docker.engines(const { &NAMESPACE }, &identity)));
        let (recorded, listed) = join(Self::recorded(home), listing).await;
        let (labelled, unread): (Vec<_>, Vec<_>) = listed.into_iter().partition_result();
        let labelled = labelled.into_iter().flatten().filter_map(|name| Self::parse(home, &identity, &name));
        let clearing = recorded?.into_iter().chain(labelled).unique_by(|scope| scope.name.clone()).map(async |scope| {
            let Some(_reclaimed) = scope.endpoint().try_reclaim()? else { return Ok(()) };
            let engine = engines.iter().find(|(daemon, _)| scope.name.starts_with(&Self::prefix(daemon)));
            OptionFuture::from(engine.map(|(_, docker)| scope.clear(docker))).await.unwrap_or(Ok(()))
        });
        let cleared = join_all(clearing).await;
        DeploymentError::all(unread.into_iter().map(DeploymentError::from).chain(cleared.into_iter().filter_map(Result::err)))
    }
}

// --- [CLIENT]

#[derive(Debug)]
pub struct SessionProcess<'engine> {
    home: &'engine Path,
    scope: SessionScope<'engine>,
    engine: &'engine Engine,
    docker: CheckoutDocker,
}

impl<'engine> SessionProcess<'engine> {
    fn over(home: &'engine Path, engine: &'engine Engine, docker: CheckoutDocker) -> io::Result<Self> {
        Ok(Self { home, scope: SessionScope::new(EngineHome::User(home), engine, &docker)?, engine, docker })
    }

    pub fn new(home: &'engine Path, engine: &'engine Engine, socket: &Path, daemon: String) -> io::Result<Self> {
        Self::over(home, engine, CheckoutDocker { daemon, socket: std::path::absolute(socket)? })
    }

    pub async fn connect(home: &'engine Path, engine: &'engine Engine, docker: &Docker) -> Result<Self, DockerError> {
        Ok(Self::over(home, engine, CheckoutDocker::reached(docker, docker.daemon_id().await?)?)?)
    }

    async fn require(&self, docker: &Docker) -> Result<(), DeploymentError> {
        let (observed, CheckoutDocker { daemon, socket }) = (docker.daemon_id().await?, &self.docker);
        (*daemon == observed).ok_or_else(|| DeploymentError::reported(FailureClass::Retry, format!("Docker socket `{}` now reaches daemon `{observed}`, expected `{daemon}`", socket.display())))
    }

    pub fn endpoint(&self) -> Endpoint { self.scope.endpoint() }

    pub fn owner(&self, session: &str) -> Owner { Owner { home: self.scope.identity.clone(), engine: self.scope.name.clone(), session: session.to_owned() } }

    fn objects(&self, docker: &Docker, session: &SessionKey) -> ProjectClient { docker.project(&Project::new(NAMESPACE, session.name()).owned_by(self.owner(session.name())), processors()) }

    pub async fn client(&self) -> Result<Client<UnixStream>, DeploymentError> {
        let server = async || {
            let home = self.scope.home;
            fs_err::tokio::create_dir_all(home.path(Location::Logs)).await?;
            let log = fs_err::tokio::OpenOptions::new().create(true).append(true).open(home.path(Location::Log { name: SESSION_NAME })).await?.into_std().await.into_file();
            let mut command = Command::new(&self.engine.path);
            command.args(["internal", "leases", "--home"]).arg(self.home).arg("--docker-socket").arg(&self.docker.socket).arg("--daemon").arg(&self.docker.daemon).stdin(Stdio::null()).stderr(log);
            Ok::<_, io::Error>(command)
        };
        self.endpoint().connect_or_start(Ready::within().into(), server).await.map_err(|source| DeploymentError::from(source).during("start the session process"))
    }

    pub(super) async fn lease<V: DeserializeOwned>(&self, request: &LeaseRequest, operation: &'static str) -> Result<(Held<UnixStream>, V), DeploymentError> {
        self.client().await?.lease(request).await.map_err(|source| DeploymentError::from(source).during(operation))
    }

    pub async fn session(&self, session: SessionKey) -> Result<(Held<UnixStream>, SessionValues), DeploymentError> { self.lease(&LeaseRequest::Session(session), "hold the session").await }
}

// --- [SERVER]

struct Sessions<'process> {
    process: &'process SessionProcess<'process>,
    docker: &'process Docker,
    receiver: Receiver,
    store: TelemetryStore,
    recordings: Mutex<BTreeMap<SessionKey, Recording>>,
    relay: sync::Mutex<Option<Relay>>,
}

impl Sessions<'_> {
    async fn open(&self, key: &SessionKey) -> Result<SessionValues, DeploymentError> {
        let id = Uuid::now_v7();
        let recorded = match key {
            SessionKey::Checkout(checkout) => Some(checkout),
            SessionKey::App(app) => fs_err::tokio::create_dir_all(self.process.scope.path("apps").join(app)).await.map(|()| Some(app))?,
            SessionKey::Fixtures => None,
        };
        self.recordings.lock().extend(recorded.map(|project| (key.clone(), Recording::start(self.docker.project(&Project::new(NAMESPACE, project), processors()), id, self.store.clone()))));
        Ok(SessionValues { id, receiver: self.receiver.clone() })
    }

    async fn expose_receiver(&self, fixtures: &ProjectClient) {
        let mut exposed = self.relay.lock().await;
        let None = &*exposed else { return };
        let receiver = RelayRequest { folder: None, alias: TELEMETRY_ALIAS.to_owned(), port: TelemetryServer::PORT, target: self.receiver.address };
        match receiver.open(fixtures).await {
            Ok(relay) => *exposed = Some(relay),
            Err(failure) => tracing::warn!(error = %Report::new(failure), "leased apps cannot reach the telemetry of their sessions"),
        }
    }

    async fn settle(&self, checkout: &str) -> Result<Option<(Lock, bool)>, DeploymentError> {
        let Self { process: SessionProcess { scope: SessionScope { home, .. }, docker: own, .. }, docker, .. } = self;
        let Some((holding, claim)) = enter(&ClaimStore::checkout(*home, checkout), *home, checkout, &claimant("end a session", Timestamp::now())).await? else { return Ok(None) };
        let is_bound = claim.state().checkout.as_ref().and_then(|checkout| checkout.docker.as_ref()).is_none_or(|bound| bound == own);
        let settled = OptionFuture::from(is_bound.then(|| claim.settle_interrupted(docker, None))).await.unwrap_or(Ok(()));
        claim.finish(settled).await.map(|()| Some((holding, is_bound)))
    }

    async fn stop(&self, app: &SessionKey) -> Result<(), DeploymentError> {
        const WITHIN: Duration = Duration::from_secs(1);
        let running = self.process.objects(self.docker, app).summaries().await?;
        let stopped = join_all(running.iter().filter_map(|container| container.id.as_deref()).map(|id| timeout(WITHIN, self.docker.stop(id)))).await;
        DeploymentError::all(stopped.into_iter().flatten().filter_map(Result::err).map(DeploymentError::from))
    }
}

impl Shared for Sessions<'_> {
    type Key = SessionKey;
    type Value = SessionValues;
    type Error = DeploymentError;

    async fn close(&self, key: &SessionKey) -> Result<(), DeploymentError> {
        let Self { process, docker, .. } = self;
        let (scope, session) = (&process.scope, key.name());
        let excuse = |outcome: Result<(), DeploymentError>, consequence: &str| outcome.unwrap_or_else(|failure| tracing::warn!(session, error = %Report::new(failure), "{consequence}"));
        let emptying = async || {
            docker.remove_scope(scope.objects(Some(session)), processors()).await?;
            let recording = self.recordings.lock().remove(key);
            let recorded = OptionFuture::from(recording.map(Recording::finish)).await.unwrap_or(Ok(()));
            excuse(recorded.map_err(DeploymentError::from), "the last output of its containers can be missing in telemetry");
            Ok::<_, DeploymentError>(())
        };
        process.require(docker).await?;
        let discarded = match key {
            SessionKey::Checkout(checkout) => {
                let settled = self.settle(checkout).await.map_err(|failure| failure.during("record what the session's tasks did"))?;
                emptying().await?;
                Settings::remove(scope.home, checkout).await?;
                match settled {
                    Some((_holding, true)) => discard_builds(&docker.project(&Project::new(NAMESPACE, checkout), processors()), scope.home).await,
                    Some((_, false)) | None => Ok(()),
                }
            }
            SessionKey::App(app) => {
                excuse(self.stop(key).await, "could not let the processes of a leased app end, so their containers go at once");
                emptying().await?;
                scope.discard_app(docker, app).await
            }
            SessionKey::Fixtures => {
                let relay = self.relay.lock().await.take();
                let closed = OptionFuture::from(relay.map(Relay::close)).await.unwrap_or(Ok(()));
                excuse(closed.map_err(DeploymentError::from), "could not end the relay of the telemetry of leased apps");
                emptying().await?;
                Ok(())
            }
        };
        excuse(discarded, "could not remove the session's images and files, which stay until the next session or `prune`");
        tracing::info!(session, "removed its objects");
        Ok(())
    }
}

struct Components<'process> {
    process: &'process SessionProcess<'process>,
    docker: &'process Docker,
    routes: &'process Routes,
}

impl Components<'_> {
    async fn containers(&self, ComponentKey { session, component }: &ComponentKey) -> Result<(Option<Lock>, Vec<ContainerSummary>), DeploymentError> {
        let SessionScope { home, name: scope, .. } = &self.process.scope;
        let holding = existing(LockFile::existing(home.path(Location::CheckoutLock { project: session.name() })).lock_async(Access::Exclusive).await)?;
        let mut listed = self.process.objects(self.docker, session).summaries().await?;
        listed.retain(|container| {
            let labels = container.labels.as_ref();
            let is_own = labelled(labels, Label::Session) == Some(session.name()) && labelled(labels, Label::Engine) == Some(scope.as_str());
            is_own && Component::read(labels).is_some_and(|part| component.contains(&Address::from(&part)))
        });
        Ok((holding, listed))
    }
}

impl<'process> Shared for Components<'process> {
    type Key = ComponentKey;
    type Value = Arc<Started<'process>>;
    type Error = DeploymentError;

    async fn close(&self, component: &ComponentKey) -> Result<(), DeploymentError> {
        self.process.require(self.docker).await?;
        let (_holding, containers) = self.containers(component).await?;
        let removed = join_all(containers.iter().filter_map(|container| container.id.as_deref()).map(|id| self.docker.stop_and_remove(id))).await;
        DeploymentError::all(removed.into_iter().filter_map(Result::err).map(DeploymentError::from))
    }
}

struct Listeners;

impl Shared for Listeners {
    type Key = ComponentKey;
    type Value = Arc<Listener>;
    type Error = DeploymentError;
}

// --- [LEASES]

struct Substitution<'server, 'process> {
    components: &'server Components<'process>,
    docker: ProjectClient,
    process: ComponentKey,
    port: Option<NonZero<u16>>,
    relay: Option<Relay>,
    leading: Option<AbortOnDropHandle<()>>,
}

impl<'server, 'process> Substitution<'server, 'process> {
    async fn start(components: &'server Components<'process>, process: ComponentKey, request: Option<RelayRequest>) -> Result<(Self, Option<NonZero<u16>>), DeploymentError> {
        let Components { process: session_process, docker, routes } = components;
        let (Records { ports: elsewhere, .. }, _) = Records::read(session_process.scope.home).await?;
        let port = request.as_ref().map(|relay| relay.port);
        let reserved = routes.reserve(&process, port, elsewhere)?;
        let mut substitution = Self { components, docker: session_process.objects(docker, &process.session), process, port, relay: None, leading: None };
        match substitution.step_aside(request).await {
            Ok(()) => {
                let port = reserved.map(|reservation| reservation.port);
                let leading = port.map(|port| routes.lead(&substitution.process, port));
                Ok((Self { leading, ..substitution }, port))
            }
            Err(failure) => DeploymentError::cleaned(Err(failure), substitution.step_back().await),
        }
    }

    async fn current(&self) -> Result<Option<(Option<Lock>, String)>, DeploymentError> {
        let (holding, listed) = self.components.containers(&self.process).await?;
        Ok(listed.into_iter().find(|container| self.docker.project.runs_currently(container)).and_then(|container| Some((holding, container.id?))))
    }

    async fn step_aside(&mut self, request: Option<RelayRequest>) -> Result<(), DeploymentError> {
        self.relay = OptionFuture::from(request.map(|request| request.open(&self.docker))).await.transpose()?;
        match (self.current().await?, &self.relay) {
            (Some((_holding, container)), Some(relay)) => Ok(relay.stand_in(&container).await?),
            (Some((_holding, container)), None) => Ok(self.docker.stop(&container).await?),
            (None, _) => Ok(()),
        }
    }

    async fn step_back(&mut self) -> Result<(), DeploymentError> {
        let routes = self.components.routes;
        drop(self.leading.take());
        routes.suspend(&self.process);
        let resumed = match (self.current().await, self.relay.take()) {
            (Ok(Some((_holding, container))), relay) => self.resume(relay, &container).await,
            (absent, relay) => {
                let closed = OptionFuture::from(relay.map(Relay::close)).await.unwrap_or(Ok(()));
                DeploymentError::cleaned(absent.map(drop), closed.map_err(DeploymentError::from))
            }
        };
        routes.restore(&self.process);
        resumed
    }

    async fn resume(&self, relay: Option<Relay>, container: &str) -> Result<(), DeploymentError> {
        let docker = &self.docker;
        let resumed = match relay {
            Some(relay) => relay.step_back(container).await,
            None => docker.relaunch(container).await,
        };
        let leading = async {
            let started = docker.current(container).await?.ok_or_else(|| DockerError::missing(container))?;
            let endpoint = self.port.and_then(|port| started.endpoint(port, IpAddr::is_loopback));
            endpoint.into_iter().for_each(|endpoint| self.components.routes.direct(&self.process, Upstream::At(endpoint)));
            Ok::<_, DeploymentError>(())
        };
        DeploymentError::cleaned(resumed.map(drop).map_err(DeploymentError::from), leading.await)
    }
}

impl Resource for Substitution<'_, '_> {
    type Action = !;
    type Error = DeploymentError;

    async fn perform(&mut self, action: !) -> Result<(), DeploymentError> { match action {} }

    async fn release(mut self) -> Result<(), Unreleased<Self, DeploymentError>> { self.step_back().await.map_err(|error| Unreleased { left: Some(self), error }) }
}

struct PublishedAddress<'server> {
    listener: Member<'server, Listeners>,
    routes: &'server Routes,
}

impl Resource for PublishedAddress<'_> {
    type Action = Upstream;
    type Error = DeploymentError;

    async fn perform(&mut self, upstream: Upstream) -> Result<(), DeploymentError> {
        self.routes.direct(self.listener.key(), upstream);
        Ok(())
    }

    async fn release(self) -> Result<(), Unreleased<Self, DeploymentError>> {
        match self.listener.key().session {
            SessionKey::App(_) => self.listener.leave().await.map_err(|error| Unreleased { left: None, error }),
            SessionKey::Checkout(_) | SessionKey::Fixtures => Ok(()),
        }
    }
}

struct LeasedFixture<'server, 'process> {
    fixture: Fixture<'server, 'process>,
    app: Option<Member<'server, Sessions<'process>>>,
    servers: Member<'server, Sessions<'process>>,
}

impl Resource for LeasedFixture<'_, '_> {
    type Action = ServerAction;
    type Error = DeploymentError;

    async fn perform(&mut self, action: ServerAction) -> Result<(), DeploymentError> { self.fixture.operate(action).await }

    async fn release(self) -> Result<(), Unreleased<Self, DeploymentError>> {
        let Self { fixture, app, servers } = self;
        let ended = OptionFuture::from(app.map(Member::leave)).await.unwrap_or(Ok(()));
        let (left, released) = fixture.release().await;
        DeploymentError::cleaned(ended, released).map_err(|error| Unreleased { left: left.map(|fixture| Self { fixture, app: None, servers }), error })
    }
}

struct SessionBroker<'server, 'process> {
    sessions: &'server Pool<Sessions<'process>>,
    components: &'server Pool<Components<'process>>,
    listeners: &'server Pool<Listeners>,
    servers: &'server Pool<Servers<'process>>,
}

impl<'server, 'process> SessionBroker<'server, 'process> {
    async fn join(&self, key: SessionKey) -> Result<(Member<'server, Sessions<'process>>, SessionValues), DeploymentError> {
        let member = self.sessions.join(key.clone(), async || self.sessions.shared().open(&key).await).await?;
        let values = SessionValues::clone(&member);
        Ok((member, values))
    }

    async fn fixture(&self, request: ResourceRequest, departed: CancellationToken) -> Result<(LeasedFixture<'server, 'process>, ResourceValues), DeploymentError> {
        let (servers, own) = self.join(SessionKey::Fixtures).await?;
        let (app, session) = OptionFuture::from(request.session.clone().map(|app| self.join(SessionKey::App(app)))).await.transpose()?.unzip();
        let (fixture, connections) = Box::pin(Fixture::lease(self.servers, &request, departed)).await?;
        _ = OptionFuture::from(app.as_ref().map(|_| self.sessions.shared().expose_receiver(&self.servers.shared().docker))).await;
        Ok((LeasedFixture { fixture, app, servers }, ResourceValues { connections, session: session.unwrap_or(own) }))
    }
}

impl Broker for SessionBroker<'_, '_> {
    type Request = LeaseRequest;
    type Status = Status;
    type Error = DeploymentError;

    async fn lend(&self, request: LeaseRequest, offer: Offer<DeploymentError>) -> Lent<DeploymentError> {
        let &Self { components, listeners, .. } = self;
        let &Components { process: session_process, docker, routes } = components.shared();
        match request {
            LeaseRequest::Session(key) => offer.lend(boxed(|| self.join(key))).await,
            LeaseRequest::Component(key) => offer.lend(async { Ok((components.join(key.clone(), async || Ok(Arc::new(routes.start(key)))).await?, ())) }).await,
            LeaseRequest::Listener { workload, port } => {
                let listening = async {
                    let upstream = routes.follow(&workload);
                    let listener = listeners.join(workload, async || Listener::open(session_process.scope.home, port, upstream).await.map(Arc::new)).await?;
                    let published = listener.port;
                    Ok::<_, DeploymentError>((PublishedAddress { listener, routes }, published))
                };
                offer.lend(listening).await
            }
            LeaseRequest::Relay { session, relay } => {
                let relaying = async {
                    let relay = relay.open(&session_process.objects(docker, &session)).await?;
                    Ok::<_, DeploymentError>((async move || relay.close().await.map_err(DeploymentError::from), ()))
                };
                offer.lend(relaying).await
            }
            LeaseRequest::Substitute { process, relay } => offer.lend(boxed(|| Substitution::start(components.shared(), process, relay))).await,
            LeaseRequest::Pause(writers) => {
                let pausing = async {
                    let halted = writers.halt(&docker.project(&Project::helper(NAMESPACE), processors()), session_process.home).await?;
                    Ok::<_, DeploymentError>((async move || halted.resume(session_process.home).await, ()))
                };
                offer.lend(pausing).await
            }
            LeaseRequest::Fixture(request) => {
                let departed = offer.departed();
                offer.lend(boxed(|| self.fixture(request, departed))).await
            }
        }
    }

    fn status(&self) -> Status { Status { sessions: self.sessions.status().into_iter().collect(), substituted: self.components.shared().routes.substituted() } }

    fn pools(&self) -> Vec<&dyn Drain<DeploymentError>> { vec![self.listeners, self.components, self.servers, self.sessions] }

    fn refusal(error: &DeploymentError) -> Refusal { refusal(error) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Host {
    pub(super) fn sessions(&self, docker: &Docker, daemon: &Daemon) -> Result<SessionProcess<'_>, DockerError> {
        Ok(SessionProcess::over(&self.home, &self.engine, CheckoutDocker::reached(docker, daemon.id.clone())?)?)
    }
}

impl SessionProcess<'_> {
    pub async fn serve(&self, grace: Duration, idle: Duration, reaper: bool, mut report: impl Write, shutdown: impl Future<Output = ()>) -> Result<(), DeploymentError> {
        let Self { scope, docker: CheckoutDocker { daemon, socket }, .. } = self;
        let failed = |source: LeaseError| DeploymentError::from(source).during("serve sessions");
        let listening = async {
            let docker = Docker::connect(zirbana_docker::Host::socket(socket))?;
            self.require(&docker).await?;
            let claim = scope.endpoint().claim().map_err(failed)?;
            scope.remember(socket).await?;
            let engines = BTreeMap::from([(daemon.clone(), docker.clone())]);
            let (emptied, others) = join(docker.remove_scope(scope.objects(None), processors()), SessionScope::clear_ended(scope.home, &engines)).await;
            emptied?;
            let discarded = scope.discard_apps(&docker).await;
            discarded.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "could not remove the images and files of apps that were leased before"));
            others.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "could not remove the objects of other engines' ended sessions"));
            let reaper = OptionFuture::from(reaper.then(|| docker.reaper(scope.objects(None), Duration::from_secs(10)))).await.transpose().unwrap_or_else(|refused| {
                tracing::warn!(error = %Report::new(refused), "Docker runs no session reaper, so the objects of a killed session process stay until the next session or `prune`");
                None
            });
            let receiver = Receiver::listen(scope.home)?;
            Ok::<_, DeploymentError>((claim.bind(&mut report).map_err(failed)?, receiver, docker, reaper))
        };
        let listening = listening.await.inspect_err(|failure| {
            let reported = report_failure(&mut report, refusal(failure));
            reported.unwrap_or_else(|unreported| tracing::warn!(error = %Report::new(unreported), "could not report why the session process did not start"));
        });
        let (listener, (receiver, incoming), docker, mut reaper) = listening?;
        let routes = Routes::default();
        let (store, ended) = (TelemetryStore::new(&receiver.history), CancellationToken::new());
        let receiving = TelemetryServer::new(store.clone(), Limits::default(), Forwarding::default()).serve(incoming, ended.clone().cancelled_owned());
        let receiving = AbortOnDropHandle::new(tokio::spawn(receiving));
        let stopped = async {
            tokio::select! {
                () = shutdown => (),
                Some(lost) = OptionFuture::from(reaper.as_mut().map(Reaper::lost)) => tracing::warn!(error = %Report::new(lost), "the session reaper ended, so its sessions end with it"),
            }
        };
        let sessions = Pool::new(Sessions { process: self, docker: &docker, receiver, store, recordings: Mutex::default(), relay: sync::Mutex::default() }, grace);
        let components = Pool::new(Components { process: self, docker: &docker, routes: &routes }, grace);
        let servers = Pool::new(Servers::new(&docker, scope.home, self.owner(SessionKey::Fixtures.name())), grace);
        let listeners = Pool::new(Listeners, grace);
        let broker = SessionBroker { sessions: &sessions, components: &components, listeners: &listeners, servers: &servers };
        let served = listener.serve(&broker, idle, stopped).await;
        let unclosed = timeout(Ready::within().into(), async {
            docker.finished().await;
            served.drain().await
        });
        let unclosed = unclosed.await.unwrap_or_default();
        let clearing = async {
            self.require(&docker).await?;
            scope.clear(&docker).await
        };
        let cleared = clearing.await;
        ended.cancel();
        let received = receiving.await.map_err(io::Error::other).flatten().map_err(DeploymentError::from);
        DeploymentError::all(unclosed.into_iter().chain(cleared.err()).chain(received.err()))
    }
}

pub(super) fn refusal(error: &DeploymentError) -> Refusal { Refusal::new(error, &Classified { class: error.class() }) }

pub(super) async fn members(home: EngineHome<'_>, checkout: &str) -> Result<Option<usize>, DeploymentError> {
    let asking = SessionScope::recorded(home).await?.into_iter().map(async |scope| scope.endpoint().status::<Status>().await);
    let answers = join_all(asking).await.into_iter().collect::<Result<Vec<_>, _>>();
    let answers = answers.map_err(|source| DeploymentError::from(source).during("ask the session process for its sessions"))?;
    let sessions = answers.into_iter().flatten().flat_map(|status| status.sessions);
    Ok(sessions.filter(|(session, _)| matches!(session, SessionKey::Checkout(project) if project == checkout)).map(|(_, occupancy)| occupancy.members).reduce(usize::saturating_add))
}
