use core::mem;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use futures::future::{OptionFuture, join, join_all};
use itertools::Itertools;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;
use zirbana::app::process::Lifecycle;
use zirbana::names::{Key, Name};
use zirbana::reference::{Address, ProcessReference};
use zirbana_docker::containers::Container;
use zirbana_docker::projects::removal::{Reaper, Scope};
use zirbana_docker::relay::Relay;
use zirbana_docker::{Docker, DockerError, Owner, Project, ProjectClient};
use zirbana_filesystem::locks::{Access, Lock, LockFile};
use zirbana_filesystem::{entries, existing};
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::pool::{Drain, Member, Occupancy, Pool, Shared};
use zirbana_leases::server::{self, Broker, Resource};
use zirbana_leases::{Client, Held, Refusal};
use zirbana_reverse_proxy::tcp::Upstream;
use zirbana_telemetry::TelemetryStore;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::TelemetryServer;
use zirbana_telemetry::storage::Forwarding;

use crate::development::addresses::{Listener, Routes};
use crate::development::checkouts::enter;
use crate::development::cleanup::discard_builds;
use crate::development::copies::Halted;
use crate::development::fixtures::{Fixture, Operation, ResourceRequest, Servers};
use crate::development::settings::Settings;
use crate::development::telemetry::{Receiver, Recording, SessionValues};
use crate::errors::class::RefusedClass;
use crate::host::engine::Engine;
use crate::host::ownership::{Component, NAMESPACE, TELEMETRY_ALIAS, home_identity, network_alias, process_name};
use crate::host::paths::{EngineHome, Location, SESSION_NAME, path_digest};
use crate::host::{Run, boxed, processors};
use crate::state::ClaimStore;
use crate::state::checkouts::{CheckoutDocker, Records, Writers};
use crate::{DeploymentError, FailureClass, during};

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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ComponentKey {
    pub(super) session: SessionKey,
    pub(super) component: Address,
}

#[derive(Debug, Deserialize, Serialize)]
struct LeaseRequest {
    session: SessionKey,
    servers: Option<ResourceRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SessionAction {
    Hold(BTreeSet<Address>),
    Retain(BTreeSet<Address>),
    Listen(BTreeMap<Address, Option<NonZero<u16>>>),
    Lead(Address, Upstream),
    Expose,
    Substitute(ProcessReference, Option<NonZero<u16>>),
    Halt(Writers),
    Restore,
    Operate { app: Name, resource: Key, operation: Operation },
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct SessionReport {
    pub(super) ports: BTreeMap<Address, NonZero<u16>>,
    pub(super) program: Option<NonZero<u16>>,
    pub(super) substituted: BTreeSet<Address>,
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

    pub(super) async fn recorded(home: EngineHome<'home>) -> io::Result<Vec<Self>> {
        let (identity, files) = (home_identity(home)?, entries(home.path(Location::Sessions)).await?);
        let names = files.iter().filter(|(path, _)| path.extension().is_some_and(|kind| kind == "sock" || kind == "docker")).filter_map(|(path, _)| path.file_stem()?.to_str());
        Ok(names.unique().map(|name| Self { home, identity: identity.clone(), name: name.to_owned() }).collect())
    }

    pub(super) async fn clear_ended(home: EngineHome<'home>, engines: &BTreeMap<String, Docker>) -> Result<(), DeploymentError> {
        let identity = home_identity(home)?;
        let listing = join_all(engines.values().map(|docker| docker.engines(const { &NAMESPACE }, &identity)));
        let (recorded, listed) = join(Self::recorded(home), listing).await;
        let (labelled, unread): (Vec<_>, Vec<_>) = listed.into_iter().partition_result();
        let labelled = labelled.into_iter().flatten().map(|name| Self { home, identity: identity.clone(), name });
        let clearing = recorded?.into_iter().chain(labelled).unique_by(|scope| scope.name.clone()).map(async |scope| {
            let Some(_reclaimed) = scope.endpoint().try_reclaim()? else { return Ok(()) };
            let engine = engines.iter().find(|(daemon, _)| scope.name.starts_with(&Self::prefix(daemon)));
            OptionFuture::from(engine.map(|(_, docker)| scope.clear(docker))).await.unwrap_or(Ok(()))
        });
        let cleared = join_all(clearing).await;
        DeploymentError::all(unread.into_iter().map(DeploymentError::from).chain(cleared.into_iter().filter_map(Result::err)))
    }

    fn digest(hash: Sha256) -> String { hex::encode(&hash.finalize().0[..Self::BYTES]) }
    fn prefix(daemon: &str) -> String { Self::digest(Sha256::new().chain_update(daemon)) }
    pub(super) fn path(&self, kind: &str) -> PathBuf { self.home.path(Location::Sessions).join(format!("{}.{kind}", self.name)) }
    fn endpoint(&self) -> Endpoint { Endpoint { socket: self.path("sock") } }
    fn objects<'scope>(&'scope self, session: Option<&'scope str>) -> Scope<'scope> { Scope { namespace: const { &NAMESPACE }, home: &self.identity, engine: &self.name, session } }

    async fn discard_app(&self, docker: &Docker, app: &str) -> Result<(), DeploymentError> {
        discard_builds(&docker.project(&Project::new(NAMESPACE, app), processors()), self.home).await?;
        existing(fs_err::tokio::remove_dir_all(self.home.path(Location::Checkout { project: app })).await)?;
        Ok(existing(fs_err::tokio::remove_dir(self.path("apps").join(app)).await).map(drop)?)
    }

    async fn discard_apps(&self, docker: &Docker) -> Result<(), DeploymentError> {
        let recorded = entries(self.path("apps")).await?;
        let discarding = recorded.iter().filter_map(|(path, _)| path.file_name()?.to_str()).map(|app| self.discard_app(docker, app));
        DeploymentError::settled(discarding).await
    }

    async fn clear(&self, docker: &Docker) -> Result<(), DeploymentError> {
        docker.remove_scope(self.objects(None), processors()).await?;
        self.discard_apps(docker).await?;
        Ok(existing(fs_err::tokio::remove_file(self.path("docker")).await).map(drop)?)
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
    pub fn new(folder: &'engine Path, engine: &'engine Engine, docker: CheckoutDocker) -> io::Result<Self> {
        let (home, docker) = (EngineHome::User(folder), CheckoutDocker { socket: std::path::absolute(&docker.socket)?, ..docker });
        let own = Sha256::new().chain_update(&engine.version).chain_update([0]).chain_update(docker.socket.as_os_str().as_encoded_bytes());
        let name = format!("{}{}", SessionScope::prefix(&docker.daemon), SessionScope::digest(own));
        Ok(Self { home: folder, scope: SessionScope { home, identity: home_identity(home)?, name }, engine, docker })
    }

    pub async fn connect(home: &'engine Path, engine: &'engine Engine, docker: &Docker) -> Result<Self, DockerError> {
        Ok(Self::new(home, engine, CheckoutDocker::reached(docker, docker.daemon_id().await?)?)?)
    }

    pub fn endpoint(&self) -> Endpoint { self.scope.endpoint() }
    pub fn owner(&self, session: &str) -> Owner { Owner { home: self.scope.identity.clone(), engine: self.scope.name.clone(), session: session.to_owned() } }

    pub(super) fn project(&self, session: &SessionKey) -> Project {
        let owner = self.owner(session.name());
        let name = match session {
            SessionKey::Checkout(project) | SessionKey::App(project) => project.clone(),
            SessionKey::Fixtures => format!("{}-{}-{}", owner.session, path_digest(Path::new(&owner.home)), owner.engine),
        };
        Project::new(NAMESPACE, name).owned_by(owner)
    }

    pub(super) async fn client(&self) -> Result<Client<UnixStream>, DeploymentError> {
        let server = async || {
            let home = self.scope.home;
            fs_err::tokio::create_dir_all(home.path(Location::Logs)).await?;
            let log = fs_err::tokio::OpenOptions::new().create(true).append(true).open(home.path(Location::Log { name: SESSION_NAME })).await?.into_std().await.into_file();
            let mut command = Command::new(&self.engine.path);
            command.args(["internal", "leases", "--home"]).arg(self.home).arg("--docker-socket").arg(&self.docker.socket).arg("--daemon").arg(&self.docker.daemon).stdin(Stdio::null()).stderr(log);
            Ok::<_, io::Error>(command)
        };
        self.endpoint().connect_or_start(Lifecycle::START_TIMEOUT.into(), server).await.map_err(during("start the session process"))
    }

    pub(super) async fn session(&self, session: SessionKey) -> Result<(Held<UnixStream>, SessionValues), DeploymentError> {
        self.lease(session, None, "hold the session").await.map(|(held, (values, IgnoredAny))| (held, values))
    }

    pub async fn serve(&self, grace: Duration, idle: Duration, reaper: Option<Duration>, mut report: impl Write, shutdown: impl Future<Output = ()>) -> Result<(), DeploymentError> {
        let Self { scope, docker: CheckoutDocker { daemon, socket }, .. } = self;
        let listening = async {
            let docker = Docker::connect(zirbana_docker::Host::socket(socket))?;
            self.require(&docker).await?;
            let claim = scope.endpoint().claim().map_err(during("serve sessions"))?;
            fs_err::tokio::symlink(socket, scope.path("docker")).await.or_else(|error| (error.kind() == io::ErrorKind::AlreadyExists).ok_or(error))?;
            let engines = BTreeMap::from([(daemon.clone(), docker.clone())]);
            let (emptied, others) = join(docker.remove_scope(scope.objects(None), processors()), SessionScope::clear_ended(scope.home, &engines)).await;
            emptied?;
            let discarded = DeploymentError::cleaned(others, scope.discard_apps(&docker).await);
            discarded.unwrap_or_else(|failure| tracing::warn!(error = %failure, "could not remove all that ended sessions left"));
            let reaper = OptionFuture::from(reaper.map(|patience| docker.reaper(scope.objects(None), patience))).await.transpose().unwrap_or_else(|refused| {
                tracing::warn!(error = %Report::new(refused), "Docker runs no session reaper, so the objects of a killed session process stay until the next session or `prune`");
                None
            });
            let receiver = Receiver::listen(scope.home)?;
            Ok::<_, DeploymentError>((claim, receiver, docker, reaper))
        };
        let listening = listening.await.inspect_err(|failure| {
            let reported = server::report(&mut report, Err(refusal(failure)));
            reported.unwrap_or_else(|unreported| tracing::warn!(error = %Report::new(unreported), "could not report why the session process did not start"));
        });
        let (claim, (receiver, incoming), docker, mut reaper) = listening?;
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
        let broker = SessionBroker {
            sessions: Pool::new(Sessions { process: self, docker: &docker, receiver, store }, grace),
            components: Pool::new(Components { process: self, docker: &docker, routes: &routes }, grace),
            listeners: Pool::new(routes.clone(), grace),
            servers: Pool::new(Servers { docker: docker.project(&self.project(&SessionKey::Fixtures), processors()), home: scope.home, .. }, grace),
        };
        let _claim = claim.serve(report, &broker, idle, stopped).await.map_err(during("serve sessions"))?;
        let unclosed = timeout(Lifecycle::START_TIMEOUT.into(), async {
            docker.finished().await;
            broker.drain().await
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

    pub(super) async fn lease<V: DeserializeOwned>(&self, session: SessionKey, servers: Option<ResourceRequest>, operation: &'static str) -> Result<(Held<UnixStream>, V), DeploymentError> {
        self.client().await?.lease(&LeaseRequest { session, servers }).await.map_err(during(operation))
    }

    async fn holding(&self, session: &SessionKey) -> io::Result<Option<Lock>> {
        existing(LockFile::existing(self.scope.home.path(Location::CheckoutLock { project: session.name() })).lock_async(Access::Exclusive).await)
    }

    async fn require(&self, docker: &Docker) -> Result<(), DeploymentError> {
        let (observed, CheckoutDocker { daemon, socket }) = (docker.daemon_id().await?, &self.docker);
        (*daemon == observed).ok_or_else(|| DeploymentError::reported(FailureClass::Retry, format!("Docker socket `{}` now reaches daemon `{observed}`, expected `{daemon}`", socket.display())))
    }
}

// --- [SERVER]

struct Session {
    docker: ProjectClient,
    values: SessionValues,
    recording: Mutex<Option<Recording>>,
    relay: sync::Mutex<Option<Relay>>,
}

struct Sessions<'process> {
    process: &'process SessionProcess<'process>,
    docker: &'process Docker,
    receiver: Receiver,
    store: TelemetryStore,
}

impl Sessions<'_> {
    async fn open(&self, key: &SessionKey) -> Result<Arc<Session>, DeploymentError> {
        let (docker, id) = (self.docker.project(&self.process.project(key), processors()), Uuid::now_v7());
        let record = || Recording::start(docker.clone(), id, self.store.clone());
        let recording = match key {
            SessionKey::Checkout(_) => Some(record()),
            SessionKey::App(app) => fs_err::tokio::create_dir_all(self.process.scope.path("apps").join(app)).await.map(|()| Some(record()))?,
            SessionKey::Fixtures => None,
        };
        let values = SessionValues { id, receiver: self.receiver.clone() };
        Ok(Arc::new(Session { docker, values, recording: Mutex::new(recording), relay: sync::Mutex::default() }))
    }

    async fn settle(&self, checkout: &str) -> Result<Option<Lock>, DeploymentError> {
        let Self { process: SessionProcess { scope: SessionScope { home, .. }, docker: own, .. }, docker, .. } = self;
        let Some((holding, claim)) = enter(&ClaimStore::checkout(*home, checkout), *home, checkout, &Run::new("session").claimant("end a session")).await? else { return Ok(None) };
        if claim.state().checkout.as_ref().and_then(|checkout| checkout.docker.as_ref()).is_some_and(|bound| bound != own) {
            return claim.finish(Ok(None)).await;
        }
        let settled = claim.settle_interrupted(docker, None).await;
        claim.finish(settled).await.map(|()| Some(holding))
    }
}

impl Shared for Sessions<'_> {
    type Key = SessionKey;
    type Value = Arc<Session>;
    type Error = DeploymentError;

    async fn close(&self, key: &SessionKey, opened: Option<&Arc<Session>>) -> Result<(), DeploymentError> {
        const WITHIN: Duration = Duration::from_secs(1);
        let Self { process, docker, .. } = self;
        let (scope, session, own) = (&process.scope, key.name(), docker.project(&process.project(key), processors()));
        let excuse = |outcome: Result<(), DeploymentError>, consequence: &str| outcome.unwrap_or_else(|failure| tracing::warn!(session, error = %failure, "{consequence}"));
        process.require(docker).await?;
        let holding = match key {
            SessionKey::Checkout(checkout) => self.settle(checkout).await.map_err(during("record what the session's tasks did"))?,
            SessionKey::App(_) => {
                let stopping = async {
                    let running = own.summaries().await?;
                    let ids = running.iter().filter_map(|container| container.id.as_deref());
                    let ending = ids.map(async |id| match timeout(WITHIN, own.stop(id)).await {
                        Ok(stopped) => Ok::<_, DeploymentError>(stopped?),
                        Err(_) => Ok(own.kill(id).await?),
                    });
                    DeploymentError::settled(ending).await
                };
                excuse(stopping.await, "could not let the processes of a leased app end, so their containers go at once");
                None
            }
            SessionKey::Fixtures => None,
        };
        if let Some(relay) = OptionFuture::from(opened.map(|opened| opened.relay.lock())).await.and_then(|mut relay| relay.take()) {
            excuse(relay.close().await.map_err(DeploymentError::from), "could not end the relay of its telemetry");
        }
        docker.remove_scope(scope.objects(Some(session)), processors()).await?;
        if let Some(recording) = opened.and_then(|opened| opened.recording.lock().take()) {
            excuse(recording.finish().await.map_err(DeploymentError::from), "the last output of its containers can be missing in telemetry");
        }
        let discarded = match (key, holding) {
            (SessionKey::Checkout(checkout), Some(_holding)) => {
                Settings::remove(scope.home, checkout).await?;
                discard_builds(&own, scope.home).await
            }
            (SessionKey::App(app), _) => scope.discard_app(docker, app).await,
            (SessionKey::Checkout(_), None) | (SessionKey::Fixtures, _) => Ok(()),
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

impl Shared for Components<'_> {
    type Key = ComponentKey;
    type Value = ();
    type Error = DeploymentError;

    async fn close(&self, key: &ComponentKey, _: Option<&()>) -> Result<(), DeploymentError> {
        self.routes.direct(key, Upstream::Gone);
        self.process.require(self.docker).await?;
        let ComponentKey { session, component } = key;
        let (_holding, own) = (self.process.holding(session).await?, self.process.project(session));
        let listed = self.docker.project(&own, processors()).summaries().await?;
        let held = listed.iter().filter(|container| {
            let labels = container.labels.as_ref();
            own.matches(labels) && Component::read(labels).is_some_and(|part| component.contains(&Address::from(&part)))
        });
        DeploymentError::settled(held.filter_map(|container| container.id.as_deref()).map(async |id| Ok(self.docker.stop_and_remove(id).await?))).await
    }
}

// --- [LEASES]

struct Substitution<'server, 'process> {
    components: &'server Components<'process>,
    docker: ProjectClient,
    component: ComponentKey,
    container: String,
    port: Option<NonZero<u16>>,
    program: Option<NonZero<u16>>,
    relay: Option<Relay> = None,
}

impl<'server, 'process> Substitution<'server, 'process> {
    async fn start(components: &'server Components<'process>, session: SessionKey, process: &ProcessReference, serving: Option<(NonZero<u16>, SocketAddr)>) -> Result<Self, DeploymentError> {
        let Components { process: own, docker, routes } = components;
        let (docker, component) = (docker.project(&own.project(&session), processors()), ComponentKey { session, component: process.into() });
        let (Records { ports: elsewhere, .. }, _) = Records::read(own.scope.home).await?;
        let (container, port) = (process_name(&docker.project, process, None), serving.map(|(port, _)| port));
        let reserved = routes.reserve(&component, port, elsewhere)?;
        let mut substitution = Self { components, docker, component, container, port, program: reserved.as_ref().map(|reservation| reservation.port), .. };
        let replacing = async {
            if let Some((port, target)) = serving {
                let alias = network_alias(&substitution.docker.project, process.hostname());
                substitution.relay = Some(Box::pin(substitution.docker.relay(&alias, port, target)).await?);
            }
            let Some((_holding, container)) = substitution.current().await? else { return Ok(()) };
            match &substitution.relay {
                Some(relay) => Ok::<_, DeploymentError>(relay.stand_in(&container.id).await?),
                None => Ok(substitution.docker.stop(&container.id).await?),
            }
        };
        if let Err(failure) = replacing.await {
            return DeploymentError::cleaned(Err(failure), substitution.step_back().await);
        }
        drop(reserved);
        substitution.program.into_iter().for_each(|port| routes.lead(&substitution.component, port));
        Ok(substitution)
    }

    async fn current(&self) -> Result<Option<(Option<Lock>, Container)>, DeploymentError> {
        let holding = self.components.process.holding(&self.component.session).await?;
        let held = self.docker.container(&self.container).await?.filter(|container| self.docker.project.matches(container.labels()));
        Ok(held.map(|container| (holding, container)))
    }

    async fn step_back(&mut self) -> Result<(), DeploymentError> {
        let (routes, relay) = (self.components.routes, self.relay.take());
        routes.suspend(&self.component);
        let resumed = match (self.current().await, relay) {
            (Ok(Some((_holding, former))), relay) => {
                let started = match relay {
                    Some(relay) => relay.step_back(&former.id).await,
                    None => self.docker.relaunch(&former.id).await,
                };
                let leading = started.map(|container| {
                    let endpoint = self.port.and_then(|port| container.endpoint(port, IpAddr::is_loopback));
                    endpoint.into_iter().for_each(|endpoint| routes.direct(&self.component, Upstream::At(endpoint)));
                });
                leading.map_err(DeploymentError::from)
            }
            (absent, relay) => {
                let closed = OptionFuture::from(relay.map(Relay::close)).await.unwrap_or(Ok(()));
                DeploymentError::cleaned(absent.map(drop), closed.map_err(DeploymentError::from))
            }
        };
        routes.restore(&self.component);
        resumed
    }
}

struct SessionLease<'server, 'process> {
    broker: &'server SessionBroker<'process>,
    session: Option<Member<'server, Sessions<'process>>>,
    servers: Option<Member<'server, Sessions<'process>>> = None,
    components: BTreeMap<Address, Member<'server, Components<'process>>> = BTreeMap::new(),
    listeners: BTreeMap<Address, Member<'server, Routes>> = BTreeMap::new(),
    substitution: Option<Substitution<'server, 'process>> = None,
    halted: Option<Halted> = None,
    fixture: Option<Fixture<'server, 'process>> = None,
}

impl SessionLease<'_, '_> {
    async fn restore(&mut self) -> Result<(), DeploymentError> {
        let home = self.broker.components.shared().process.home;
        let resumed = OptionFuture::from(self.halted.take().map(|halted| halted.resume(home))).await.unwrap_or(Ok(()));
        let returned = OptionFuture::from(self.substitution.as_mut().map(Substitution::step_back)).await.unwrap_or(Ok(()));
        self.substitution.take_if(|_| returned.is_ok());
        DeploymentError::cleaned(resumed, returned)
    }
}

impl Resource for SessionLease<'_, '_> {
    type Action = SessionAction;
    type Answer = SessionReport;
    type Error = DeploymentError;

    async fn perform(&mut self, action: SessionAction) -> Result<SessionReport, DeploymentError> {
        let SessionBroker { components, listeners, .. } = self.broker;
        let &Components { process, docker, routes } = components.shared();
        let session = self.session.as_ref().ok_or_else(|| DeploymentError::unresolved("a session that has not ended"))?;
        let key = session.key().clone();
        match action {
            SessionAction::Hold(held) => {
                let named = held.into_iter().map(|component| (component, ()));
                let open = async |component: &ComponentKey, ()| {
                    routes.direct(component, Upstream::Awaited);
                    Ok(())
                };
                join_missing(components, &key, &mut self.components, named, open).await?;
            }
            SessionAction::Retain(held) => self.components.retain(|component, _| held.contains(component)),
            SessionAction::Listen(recorded) => {
                self.listeners.retain(|workload, _| recorded.contains_key(workload));
                let open = async |workload: &ComponentKey, port| Listener::open(process.scope.home, port, routes.follow(workload)).await.map(Arc::new);
                join_missing(listeners, &key, &mut self.listeners, recorded, open).await?;
            }
            SessionAction::Lead(workload, upstream) => self.listeners.get(&workload).into_iter().for_each(|listener| routes.direct(listener.key(), upstream)),
            SessionAction::Expose => {
                let Session { docker, values, relay, .. } = &***self.servers.as_ref().unwrap_or(session);
                let mut relay = relay.lock().await;
                if relay.is_none() {
                    *relay = Some(Box::pin(docker.relay(TELEMETRY_ALIAS, TelemetryServer::PORT, values.receiver.address)).await?);
                }
            }
            SessionAction::Substitute(process, port) => {
                self.restore().await?;
                let published = self.listeners.get(&Address::from(&process)).map(|listener| SocketAddr::from((Ipv4Addr::LOCALHOST, listener.port.get())));
                self.substitution = Some(Substitution::start(components.shared(), key.clone(), &process, port.zip(published)).await?);
            }
            SessionAction::Halt(writers) => self.halted = Some(writers.halt(&docker.project(&Project::helper(NAMESPACE), processors()), process.home).await?),
            SessionAction::Restore => self.restore().await?,
            SessionAction::Operate { app, resource, operation } => {
                let fixture = self.fixture.as_ref().ok_or_else(|| DeploymentError::refused(&resource, "this session leases no servers"))?;
                fixture.operate(&app, &resource, operation).await?;
            }
        }
        Ok(SessionReport {
            ports: self.listeners.iter().map(|(workload, listener)| (workload.clone(), listener.port)).collect(),
            program: self.substitution.as_ref().and_then(|substitution| substitution.program),
            substituted: routes.substituted(&key),
        })
    }

    async fn release(&mut self) -> Result<(), DeploymentError> {
        let restored = self.restore().await;
        let ended = match self.session.take_if(|session| matches!(session.key(), SessionKey::App(_))) {
            Some(app) => {
                self.components.clear();
                let closed = DeploymentError::settled(mem::take(&mut self.listeners).into_values().map(Member::leave)).await;
                DeploymentError::cleaned(closed, app.leave().await)
            }
            None => Ok(()),
        };
        let released = OptionFuture::from(self.fixture.as_mut().map(Fixture::release)).await.unwrap_or(Ok(()));
        DeploymentError::all([restored, ended, released].into_iter().filter_map(Result::err))
    }
}

struct SessionBroker<'process> {
    sessions: Pool<Sessions<'process>>,
    components: Pool<Components<'process>>,
    listeners: Pool<Routes>,
    servers: Pool<Servers<'process>>,
}

impl Broker for SessionBroker<'_> {
    type Request = LeaseRequest;
    type Status = Vec<(SessionKey, Occupancy)>;
    type Error = DeploymentError;

    async fn lend(&self, LeaseRequest { session, servers }: LeaseRequest, departed: CancellationToken) -> Result<(impl Resource<Error = DeploymentError>, impl Serialize), DeploymentError> {
        let join = async |key: SessionKey| self.sessions.join(key.clone(), async || self.sessions.shared().open(&key).await).await;
        let leasing = async {
            let fixtures = OptionFuture::from(servers.as_ref().map(|_| join(SessionKey::Fixtures))).await.transpose()?;
            let session = join(session).await?;
            let fixture = OptionFuture::from(servers.map(|request| Box::pin(Fixture::lease(&self.servers, request, departed)))).await.transpose()?;
            let values = (session.values.clone(), fixture.as_ref().map(|fixture| fixture.leased.clone()));
            Ok::<_, DeploymentError>((SessionLease { broker: self, session: Some(session), servers: fixtures, fixture, .. }, values))
        };
        boxed(|| leasing).await
    }

    fn status(&self) -> Self::Status { self.sessions.status().into_iter().collect() }
    fn pools(&self) -> Vec<&dyn Drain<DeploymentError>> { vec![&self.listeners, &self.components, &self.servers, &self.sessions] }
    fn refusal(error: &DeploymentError) -> Refusal { refusal(error) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn refusal(error: &DeploymentError) -> Refusal { Refusal::new(error, &RefusedClass { class: error.class() }) }

pub(super) async fn members(home: EngineHome<'_>, checkout: &str) -> Result<Option<usize>, DeploymentError> {
    let asking = SessionScope::recorded(home).await?.into_iter().map(async |scope| scope.endpoint().status::<Vec<(SessionKey, Occupancy)>>().await);
    let answers = join_all(asking).await.into_iter().collect::<Result<Vec<_>, _>>();
    let answers = answers.map_err(during("ask the session process for its sessions"))?;
    let sessions = answers.into_iter().flatten().flatten();
    Ok(sessions.filter(|(session, _)| matches!(session, SessionKey::Checkout(project) if project == checkout)).map(|(_, occupancy)| occupancy.members).reduce(usize::saturating_add))
}

async fn join_missing<'server, S: Shared<Key = ComponentKey, Error = DeploymentError>, Stated>(
    pool: &'server Pool<S>,
    session: &SessionKey,
    held: &mut BTreeMap<Address, Member<'server, S>>,
    named: impl IntoIterator<Item = (Address, Stated)>,
    open: impl AsyncFn(&ComponentKey, Stated) -> Result<S::Value, DeploymentError>,
) -> Result<(), DeploymentError> {
    let joining = named.into_iter().filter(|(component, _)| !held.contains_key(component)).map(async |(component, stated)| {
        let key = ComponentKey { session: session.clone(), component: component.clone() };
        Ok((component, pool.join(key.clone(), async || open(&key, stated).await).await?))
    });
    let joined = DeploymentError::settled::<_, Vec<_>>(joining).await?;
    held.extend(joined);
    Ok(())
}
