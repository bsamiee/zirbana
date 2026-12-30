use core::future::ready;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::{self, Write};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use bollard::models::ContainerSummary;
use futures::future::{OptionFuture, join_all};
use jiff::Timestamp;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;
use zirbana::app::process::Ready;
use zirbana::reference::Address;
use zirbana_docker::projects::removal::{Reaper, Scope};
use zirbana_docker::relay::Relay;
use zirbana_docker::{Daemon, Docker, DockerError, Label, Owner, Project};
use zirbana_filesystem::locks::{Access, Lock, LockFile};
use zirbana_filesystem::{entries, existing};
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::pool::{Drain, Member, Occupancy, Pool, Shared};
use zirbana_leases::server::{Broker, Unreleased, report_failure};
use zirbana_leases::{Client, Held, LeaseError, Refusal};
use zirbana_reverse_proxy::tcp::Upstream;
use zirbana_telemetry::TelemetryStore;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::{Forwarding, TelemetryServer};

use crate::application::task::settle_interrupted;
use crate::definition::values::Connections;
use crate::development::addresses::{Listener, Routes, Started};
use crate::development::checkouts::reclaimed;
use crate::development::cleanup::{collect_sessions, discard_builds};
use crate::development::fixtures::{Fixture, Fixtures, ResourceRequest, ServerAction};
use crate::development::settings::Settings;
use crate::development::telemetry::{Receiver, Recording, SessionValues};
use crate::development::writers::Halted;
use crate::errors::class::Classified;
use crate::host::engine::Engine;
use crate::host::ownership::{Component, NAMESPACE, TELEMETRY_ALIAS, home_identity, labelled};
use crate::host::paths::{Directory, EngineHome, Location, SESSION_NAME};
use crate::host::{claimant, processors};
use crate::state::checkouts::{Records, Writers};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const SCOPE_BYTES: usize = 8;

pub(super) const FIXTURES: &str = "fixtures";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionKey {
    pub checkout: String,
}

impl SessionKey {
    pub fn checkout(checkout: impl Into<String>) -> Self { Self { checkout: checkout.into() } }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentKey {
    pub checkout: String,
    pub component: Address,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Substitute {
    pub process: ComponentKey,
    pub alias: String,
    pub serves: Option<Serves>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Serves {
    pub port: NonZero<u16>,
    pub published: NonZero<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseRequest {
    Session(SessionKey),
    Component(ComponentKey),
    Substitute(Substitute),
    Listener {
        workload: ComponentKey,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        port: Option<NonZero<u16>>,
        lingers: bool,
    },
    Pause,
    Relay {
        checkout: String,
        alias: String,
        port: NonZero<u16>,
        target: SocketAddr,
    },
    Fixture(ResourceRequest),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseAction {
    Direct(Upstream),
    Halt(Writers),
    Server(ServerAction),
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum LeaseValues {
    Session(SessionValues),
    Component(()),
    Substitute(Option<NonZero<u16>>),
    Listener(NonZero<u16>),
    Pause(()),
    Relay(()),
    Fixture(ResourceValues),
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ResourceValues {
    pub(super) connections: Connections,
    pub(super) session: SessionValues,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub sessions: Vec<(SessionKey, Occupancy)>,
    pub substituted: BTreeSet<ComponentKey>,
}

// --- [CLIENT]

#[derive(Debug)]
pub struct SessionProcess<'engine> {
    home: &'engine Path,
    identity: String,
    engine: &'engine Engine,
    daemon: String,
    socket: PathBuf,
    scope: String,
}

impl<'engine> SessionProcess<'engine> {
    pub fn new(home: &'engine Path, engine: &'engine Engine, socket: &Path, daemon: String) -> io::Result<Self> {
        let socket = std::path::absolute(socket)?;
        let digest = Sha256::new().chain_update(&engine.version).chain_update([0]).chain_update(socket.as_os_str().as_encoded_bytes());
        let scope = format!("{}{}", prefix(&daemon), digest_prefix(digest));
        Ok(Self { home, identity: home_identity(EngineHome::User(home))?, engine, daemon, socket, scope })
    }

    pub async fn connect(home: &'engine Path, engine: &'engine Engine, docker: &Docker) -> Result<Self, DockerError> { Ok(Self::new(home, engine, socket(docker)?, native(docker).await?)?) }

    pub(super) fn observed(home: &'engine Path, engine: &'engine Engine, docker: &Docker, daemon: &Daemon) -> Result<Self, DockerError> {
        Ok(Self::new(home, engine, socket(docker)?, identity(daemon.info.id.clone())?)?)
    }

    fn require(&self, observed: &str) -> Result<(), DeploymentError> {
        (self.daemon == observed)
            .ok_or_else(|| DeploymentError::reported(FailureClass::Retry, format!("Docker socket `{}` now reaches daemon `{observed}`, expected `{}`", self.socket.display(), self.daemon)))
    }

    #[must_use]
    pub fn endpoint(&self) -> Endpoint { endpoint(EngineHome::User(self.home), &self.scope) }

    #[must_use]
    pub fn owner(&self, session: &str) -> Owner { Owner { home: self.identity.clone(), engine: self.scope.clone(), session: session.to_owned() } }

    async fn connect_or_start(&self) -> Result<Client<UnixStream>, LeaseError> {
        let home = EngineHome::User(self.home);
        let server = async || {
            fs_err::tokio::create_dir_all(home.path(Location::Logs)).await?;
            let log = fs_err::tokio::OpenOptions::new().create(true).append(true).open(home.path(Location::Log { name: SESSION_NAME })).await?.into_std().await.into_file();
            let mut command = Command::new(&self.engine.path);
            command.args(["internal", "leases", "--home"]).arg(self.home).arg("--docker-socket").arg(&self.socket).arg("--daemon").arg(&self.daemon).stdin(Stdio::null()).stderr(log);
            Ok::<_, io::Error>(command)
        };
        self.endpoint().connect_or_start(Ready::within().into(), server).await
    }

    pub async fn client(&self) -> Result<Client<UnixStream>, DeploymentError> { self.connect_or_start().await.map_err(|source| DeploymentError::from(source).during("start the session process")) }

    pub async fn hold(&self, checkout: &str) -> Result<Held<UnixStream>, DeploymentError> { Ok(self.join::<IgnoredAny>(checkout).await?.0) }

    pub(super) async fn session(&self, checkout: &str) -> Result<(Held<UnixStream>, SessionValues), DeploymentError> { self.join(checkout).await }

    async fn join<V: DeserializeOwned>(&self, checkout: &str) -> Result<(Held<UnixStream>, V), DeploymentError> {
        let request = LeaseRequest::Session(SessionKey::checkout(checkout));
        self.client().await?.lease(&request).await.map_err(|source| DeploymentError::from(source).during("hold the session"))
    }

    pub(super) async fn with_resources<T>(&self, request: ResourceRequest, work: impl AsyncFnOnce(Connections) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let failed = |source: LeaseError| DeploymentError::from(source).during("exchange a fixture with the session process");
        let (held, ResourceValues { connections, .. }) = self.client().await?.lease(&LeaseRequest::Fixture(request)).await.map_err(failed)?;
        DeploymentError::cleaned(work(connections).await, held.release().await.map_err(failed))
    }

    async fn remember(&self) -> io::Result<()> {
        let path = self.endpoint().socket.with_extension("docker");
        match fs_err::tokio::symlink(&self.socket, &path).await {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (fs_err::tokio::read_link(path).await? == self.socket).ok_or(error),
            result => result,
        }
    }

    fn removable<'scope>(&'scope self, session: Option<&'scope str>) -> Scope<'scope> { Scope { namespace: const { &NAMESPACE }, home: &self.identity, engine: &self.scope, session } }
}

// --- [SERVER]

struct Sessions<'process> {
    process: &'process SessionProcess<'process>,
    docker: &'process Docker,
    receiver: Receiver,
    store: TelemetryStore,
    recordings: Mutex<BTreeMap<String, Recording>>,
    relays: AsyncMutex<BTreeMap<String, Relay>>,
}

impl Sessions<'_> {
    fn open(&self, checkout: &str) -> SessionValues {
        let id = Uuid::now_v7();
        let recording = (checkout != FIXTURES).then(|| (checkout.to_owned(), Recording::start(self.docker.clone(), checkout, id, self.store.clone())));
        self.recordings.lock().extend(recording);
        SessionValues { id, receiver: self.receiver.clone() }
    }

    async fn expose_receiver(&self, checkout: &str, project: &Project) {
        let mut relays = self.relays.lock().await;
        let Entry::Vacant(vacant) = relays.entry(checkout.to_owned()) else { return };
        let relaying = async {
            let relay = Box::pin(self.docker.relay(project, TelemetryServer::PORT, self.receiver.address)).await?;
            relay.answer_to(TELEMETRY_ALIAS).await.map(|()| relay)
        };
        match relaying.await {
            Ok(relay) => _ = vacant.insert(relay),
            Err(failure) => tracing::warn!(error = %Report::new(failure), "leased apps cannot reach the telemetry of their sessions"),
        }
    }

    async fn stop_app(&self, session: &str) {
        const WITHIN: Duration = Duration::from_secs(1);
        let stopping = async {
            let running = self.docker.project_containers(&Project::new(NAMESPACE, session)).await?;
            let stopped = join_all(running.iter().filter_map(|held| held.id.as_deref()).map(|id| timeout(WITHIN, self.docker.stop(id)))).await;
            DeploymentError::all(stopped.into_iter().flatten().filter_map(Result::err).map(DeploymentError::from))
        };
        stopping.await.unwrap_or_else(|failure| tracing::warn!(session, error = %Report::new(failure), "could not let the processes of a leased app end, so their containers go at once"));
    }

    async fn discard_images(&self, session: &str) {
        let discarded = discard_builds(self.docker, EngineHome::User(self.process.home), &Project::new(NAMESPACE, session), processors()).await;
        discarded.unwrap_or_else(|failure| tracing::warn!(session, error = %Report::new(failure), "could not remove the session's images, which stay until `prune`"));
    }

    async fn close_checkout(&self, checkout: &str) -> Result<(), DeploymentError> {
        let bound = processors();
        let settled = settled(self.process, self.docker, checkout).await.map_err(|failure| failure.during("record what the session's tasks did"))?;
        let relay = self.relays.lock().await.remove(checkout);
        let closed = OptionFuture::from(relay.map(Relay::close)).await.transpose();
        closed.map_or_else(|failure| tracing::warn!(checkout, error = %Report::new(failure), "could not end the relay of its telemetry"), drop);
        self.docker.remove_scope(self.process.removable(Some(checkout)), bound).await?;
        Settings::remove(EngineHome::User(self.process.home), checkout).await?;
        let recording = self.recordings.lock().remove(checkout);
        let recorded = OptionFuture::from(recording.map(Recording::finish)).await.transpose();
        recorded.map_or_else(|failure| tracing::warn!(checkout, error = %Report::new(failure), "the last output of its containers can be missing in telemetry"), drop);
        let discarding = settled.as_ref().filter(|(_, is_bound)| *is_bound).map(|_| self.discard_images(checkout));
        _ = OptionFuture::from(discarding).await;
        tracing::info!(checkout, "removed its objects");
        Ok(())
    }
}

impl Shared for Sessions<'_> {
    type Key = SessionKey;
    type Value = SessionValues;
    type Error = DeploymentError;

    async fn close(&self, SessionKey { checkout }: &SessionKey) -> Result<(), DeploymentError> {
        self.process.require(&native(self.docker).await?)?;
        self.close_checkout(checkout).await
    }
}

struct Components<'process> {
    process: &'process SessionProcess<'process>,
    docker: &'process Docker,
    routes: &'process Routes,
}

impl Components<'_> {
    async fn on_each<E>(
        &self,
        ComponentKey { checkout, component }: &ComponentKey,
        is_affected: impl Fn(&Project, &ContainerSummary) -> bool,
        change: impl AsyncFn(&str) -> Result<(), E>,
    ) -> Result<(), DeploymentError>
    where
        DeploymentError: From<E>,
    {
        let lock = EngineHome::User(self.process.home).path(Location::CheckoutLock { project: checkout });
        let _holding = existing(LockFile::existing(lock).lock_async(Access::Exclusive).await)?;
        let project = Project::new(NAMESPACE, checkout);
        let owner = [(Label::Session, checkout.as_str()), (Label::Engine, self.process.scope.as_str())];
        let is_part = |held: &&ContainerSummary| {
            let labels = held.labels.as_ref();
            Component::read(labels).is_some_and(|part| component.contains(&Address::from(&part))) && owner.iter().all(|&(label, value)| labelled(labels, label) == Some(value))
        };
        let listed = self.docker.project_containers(&project).await?;
        let affected = listed.iter().filter(is_part).filter(|held| is_affected(&project, held));
        let changed = join_all(affected.filter_map(|held| held.id.as_deref()).map(|container| change(container))).await;
        DeploymentError::all(changed.into_iter().filter_map(Result::err).map(DeploymentError::from))
    }

    async fn step_aside(&self, Substitution { process, serves, relay, .. }: &mut Substitution, alias: &str) -> Result<(), DeploymentError> {
        let project = Project { owner: Some(self.process.owner(&process.checkout)), ..Project::new(NAMESPACE, &*process.checkout) };
        let relaying = serves.map(async |Serves { port, published }| {
            let network = project.network();
            match self.docker.network(&network.name).await? {
                Some(_) => (),
                None => drop(self.docker.ensure_network(&project.namespace, network).await?),
            }
            Box::pin(self.docker.relay(&project, port, (Ipv4Addr::LOCALHOST, published.get()).into())).await
        });
        *relay = OptionFuture::from(relaying).await.transpose()?;
        match relay {
            None => self.on_each(process, Project::runs_currently, async |id| self.docker.stop(id).await).await,
            Some(relay) => {
                self.on_each(process, Project::runs_currently, async |id| relay.stand_in(id).await).await?;
                Ok(relay.answer_to(alias).await?)
            }
        }
    }

    async fn step_back(&self, Substitution { process, serves, relay, leading }: &mut Substitution) -> Result<(), DeploymentError> {
        drop(leading.take());
        self.routes.suspend(process);
        let relay = Mutex::new(relay.take());
        let resuming = async |id: &str| {
            let standing = relay.lock().take();
            self.resume(process, *serves, standing, id).await
        };
        let resumed = self.on_each(process, Project::runs_currently, resuming).await;
        let closed = OptionFuture::from(relay.into_inner().map(Relay::close)).await.transpose();
        self.routes.restore(process);
        DeploymentError::cleaned(resumed, closed.map(drop).map_err(DeploymentError::from))
    }

    async fn resume(&self, process: &ComponentKey, serves: Option<Serves>, relay: Option<Relay>, container: &str) -> Result<(), DeploymentError> {
        let project = Project { owner: Some(self.process.owner(&process.checkout)), ..Project::new(NAMESPACE, &*process.checkout) };
        let resumed = match relay {
            Some(relay) => relay.step_back(container).await,
            None => self.docker.relaunch(&project, container).await,
        };
        let leading = async {
            let started = match self.docker.container(container).await? {
                None => self.docker.renewed(&project, container).await?.ok_or_else(|| DockerError::missing(container))?,
                Some(started) => started,
            };
            let endpoint = serves.and_then(|Serves { port, .. }| started.endpoint(port, IpAddr::is_loopback));
            endpoint.into_iter().for_each(|endpoint| self.routes.direct(process, Upstream::At(endpoint)));
            Ok::<_, DeploymentError>(())
        };
        DeploymentError::cleaned(resumed.map(drop).map_err(DeploymentError::from), leading.await)
    }
}

impl<'process> Shared for Components<'process> {
    type Key = ComponentKey;
    type Value = Arc<Started<'process>>;
    type Error = DeploymentError;

    async fn close(&self, component: &ComponentKey) -> Result<(), DeploymentError> {
        self.process.require(&native(self.docker).await?)?;
        self.on_each(component, |_, _| true, async |id| self.docker.stop_and_remove(id).await).await
    }
}

struct Substitution {
    process: ComponentKey,
    serves: Option<Serves>,
    relay: Option<Relay>,
    leading: Option<AbortOnDropHandle<()>>,
}

struct Listeners;

impl Shared for Listeners {
    type Key = ComponentKey;
    type Value = Arc<Listener>;
    type Error = DeploymentError;

    fn close(&self, _: &Self::Key) -> impl Future<Output = Result<(), DeploymentError>> { ready(Ok(())) }
}

struct Offers<'offers, 'process> {
    process: &'process SessionProcess<'process>,
    docker: &'process Docker,
    routes: &'process Routes,
    sessions: &'offers Pool<Sessions<'process>>,
    components: &'offers Pool<Components<'process>>,
    listeners: &'offers Pool<Listeners>,
    fixtures: &'offers Fixtures<'process>,
}

impl<'offers, 'process> Offers<'offers, 'process> {
    async fn join(&self, key: SessionKey) -> Result<Member<'offers, Sessions<'process>>, DeploymentError> {
        let (sessions, checkout) = (self.sessions, key.checkout.clone());
        sessions.join(key, async || Ok(sessions.shared().open(&checkout))).await
    }

    async fn end_app(&self, app: Member<'offers, Sessions<'process>>) -> Result<(), DeploymentError> {
        let session = app.key().checkout.clone();
        self.sessions.shared().stop_app(&session).await;
        app.leave().await?;
        let discarded = discard_app(EngineHome::User(self.process.home), &self.process.scope, self.docker, &session, processors()).await;
        discarded
            .unwrap_or_else(|failure| tracing::warn!(session, error = %Report::new(failure), "could not remove the images and files of a leased app, which stay until the next session or `prune`"));
        Ok(())
    }
}

enum Resource<'offers, 'process> {
    Session { _member: Member<'offers, Sessions<'process>> },
    Component { _member: Member<'offers, Components<'process>> },
    Substitute(Box<Substitution>),
    Listener { member: Member<'offers, Listeners>, lingers: bool },
    Paused(Option<Halted>),
    Relay(Relay),
    Fixture { fixture: Box<Fixture<'offers, 'process>>, app: Option<Member<'offers, Sessions<'process>>>, servers: Member<'offers, Sessions<'process>> },
}

impl<'offers, 'process> Broker for Offers<'offers, 'process> {
    type Request = LeaseRequest;
    type Resource = Resource<'offers, 'process>;
    type Values = LeaseValues;
    type Action = LeaseAction;
    type Status = Status;
    type Error = DeploymentError;

    async fn acquire(&self, request: LeaseRequest, departed: CancellationToken) -> Result<(Self::Resource, LeaseValues), DeploymentError> {
        let Self { process, docker, routes, components, listeners, fixtures, .. } = *self;
        match request {
            LeaseRequest::Session(key) => {
                let member = self.join(key).await?;
                let values = (*member).clone();
                Ok((Resource::Session { _member: member }, LeaseValues::Session(values)))
            }
            LeaseRequest::Component(key) => {
                let member = components.join(key.clone(), async || Ok(Arc::new(routes.start(key)))).await?;
                Ok((Resource::Component { _member: member }, LeaseValues::Component(())))
            }
            LeaseRequest::Substitute(Substitute { process, alias, serves }) => {
                let (Records { ports: elsewhere, .. }, _) = Records::read(EngineHome::User(self.process.home)).await?;
                let reserved = routes.reserve(&process, serves.map(|serves| serves.port), elsewhere)?;
                let mut substitution = Substitution { process, serves, relay: None, leading: None };
                match components.shared().step_aside(&mut substitution, &alias).await {
                    Ok(()) => {
                        let port = reserved.map(|reservation| reservation.port);
                        substitution.leading = port.map(|port| routes.lead(&substitution.process, port));
                        Ok((Resource::Substitute(Box::new(substitution)), LeaseValues::Substitute(port)))
                    }
                    Err(failure) => DeploymentError::cleaned(Err(failure), components.shared().step_back(&mut substitution).await),
                }
            }
            LeaseRequest::Listener { workload, port, lingers } => {
                let upstream = routes.follow(&workload);
                let listener = listeners.join(workload, async || Listener::open(EngineHome::User(process.home), port, upstream).await.map(Arc::new)).await?;
                let published = listener.port;
                Ok((Resource::Listener { member: listener, lingers }, LeaseValues::Listener(published)))
            }
            LeaseRequest::Pause => Ok((Resource::Paused(None), LeaseValues::Pause(()))),
            LeaseRequest::Relay { checkout, alias, port, target } => {
                let project = Project { owner: Some(process.owner(&checkout)), ..Project::new(NAMESPACE, checkout) };
                let relay = Box::pin(docker.relay(&project, port, target)).await?;
                relay.answer_to(&alias).await?;
                Ok((Resource::Relay(relay), LeaseValues::Relay(())))
            }
            LeaseRequest::Fixture(request) => {
                let servers = self.join(SessionKey::checkout(FIXTURES)).await?;
                let recording = request.session.as_deref().map(|session| fs_err::tokio::create_dir_all(leased_apps(EngineHome::User(process.home), &process.scope).join(session)));
                OptionFuture::from(recording).await.transpose()?;
                let app = OptionFuture::from(request.session.as_deref().map(|session| self.join(SessionKey::checkout(session)))).await.transpose()?;
                let (fixture, connections) = Box::pin(fixtures.lease(&request, departed)).await?;
                _ = OptionFuture::from(app.as_ref().map(|_| self.sessions.shared().expose_receiver(FIXTURES, &fixtures.servers.shared().project))).await;
                let session = SessionValues::clone(app.as_ref().unwrap_or(&servers));
                Ok((Resource::Fixture { fixture: Box::new(fixture), app, servers }, LeaseValues::Fixture(ResourceValues { connections, session })))
            }
        }
    }

    async fn perform(&self, leased: &mut Self::Resource, action: LeaseAction) -> Result<(), DeploymentError> {
        match (leased, action) {
            (Resource::Listener { member, .. }, LeaseAction::Direct(upstream)) => {
                self.routes.direct(member.key(), upstream);
                Ok(())
            }
            (Resource::Paused(halted), LeaseAction::Halt(writers)) => {
                *halted = Some(writers.halt(self.docker, self.process.home).await?);
                Ok(())
            }
            (Resource::Fixture { fixture, .. }, LeaseAction::Server(action)) => self.fixtures.operate(fixture, action).await,
            (_, LeaseAction::Direct(_)) => Err(DeploymentError::reported(FailureClass::Refused, "only the address of a process can lead elsewhere")),
            (_, LeaseAction::Halt(_)) => Err(DeploymentError::reported(FailureClass::Refused, "only a pause can halt what writes in a checkout")),
            (_, LeaseAction::Server(_)) => Err(DeploymentError::reported(FailureClass::Refused, "only a fixture has servers to stop, crash or start")),
        }
    }

    async fn release(&self, resource: Self::Resource) -> Result<(), Unreleased<Self::Resource, DeploymentError>> {
        let ended = |error| Unreleased { left: None, error };
        match resource {
            Resource::Session { .. } | Resource::Component { .. } | Resource::Listener { lingers: true, .. } | Resource::Paused(None) => Ok(()),
            Resource::Listener { member, lingers: false } => member.leave().await.map_err(ended),
            Resource::Substitute(mut substitution) => {
                let resumed = self.components.shared().step_back(&mut substitution).await;
                resumed.map_err(|error| Unreleased { left: Some(Resource::Substitute(substitution)), error })
            }
            Resource::Paused(Some(halted)) => halted.resume(self.process.home).await.map_err(ended),
            Resource::Relay(relay) => relay.close().await.map_err(|failure| ended(failure.into())),
            Resource::Fixture { fixture, app, servers } => {
                let stopped = OptionFuture::from(app.map(|app| self.end_app(app))).await.unwrap_or(Ok(()));
                let (left, released) = self.fixtures.release(*fixture).await;
                let left = left.map(|fixture| Resource::Fixture { fixture: Box::new(fixture), app: None, servers });
                DeploymentError::cleaned(stopped, released).map_err(|error| Unreleased { left, error })
            }
        }
    }

    fn status(&self) -> Status { Status { sessions: self.sessions.status().into_iter().collect(), substituted: self.routes.substituted() } }

    fn pools(&self) -> Vec<&dyn Drain<DeploymentError>> { vec![self.listeners, self.components, &self.fixtures.servers, self.sessions] }

    fn refusal(error: &DeploymentError) -> Refusal { refusal(error) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl SessionProcess<'_> {
    pub async fn serve(&self, grace: Duration, idle: Duration, reaper: bool, mut report: impl Write, shutdown: impl Future<Output = ()>) -> Result<(), DeploymentError> {
        let bound = processors();
        let failed = |source: LeaseError| DeploymentError::from(source).during("serve sessions");
        let listening = async {
            let docker = Docker::connect(zirbana_docker::Host::socket(&self.socket))?;
            self.require(&native(&docker).await?)?;
            let claim = self.endpoint().claim().map_err(failed)?;
            self.remember().await?;
            let scope = self.removable(None);
            let other = collect_sessions([(&self.daemon, &docker)], EngineHome::User(self.home), bound);
            let (emptied, collected) = tokio::join!(docker.remove_scope(scope, bound), other);
            emptied?;
            let discarded = discard_apps(EngineHome::User(self.home), &self.scope, &docker, bound).await;
            discarded.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "could not remove the images and files of apps that were leased before"));
            collected.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "could not remove the objects of other engines' ended sessions"));
            let running = OptionFuture::from(reaper.then(|| docker.reaper(scope, Duration::from_secs(10)))).await.and_then(|result| {
                result
                    .inspect_err(
                        |refused| tracing::warn!(error = %Report::new(refused), "Docker runs no session reaper, so the objects of a killed session process stay until the next session or `prune`"),
                    )
                    .ok()
            });
            let receiver = Receiver::listen(EngineHome::User(self.home))?;
            Ok::<_, DeploymentError>((claim.bind(&mut report).map_err(failed)?, receiver, docker, running))
        };
        let listening = listening.await.inspect_err(|failure| {
            let reported = report_failure(&mut report, refusal(failure));
            reported.unwrap_or_else(|unreported| tracing::warn!(error = %Report::new(unreported), "could not report why the session process did not start"));
        });
        let (listener, (receiver, incoming), docker, mut running) = listening?;
        let routes = Routes::default();
        let (store, ended) = (TelemetryStore::new(&receiver.history), CancellationToken::new());
        let receiving = TelemetryServer::new(store.clone(), Limits::default(), Forwarding::default()).serve(incoming, ended.clone().cancelled_owned());
        let receiving = AbortOnDropHandle::new(tokio::spawn(receiving));
        let sessions = Pool::new(Sessions { process: self, docker: &docker, receiver, store, recordings: Mutex::default(), relays: AsyncMutex::default() }, grace);
        let stopped = async {
            tokio::select! {
                () = shutdown => (),
                Some(lost) = OptionFuture::from(running.as_mut().map(Reaper::lost)) => tracing::warn!(error = %Report::new(lost), "the session reaper ended, so its sessions end with it"),
            }
        };
        let components = Pool::new(Components { process: self, docker: &docker, routes: &routes }, grace);
        let listeners = Pool::new(Listeners, grace);
        let fixtures = Fixtures::new(&docker, self.home, self.owner(FIXTURES), grace);
        let offers = Offers { process: self, docker: &docker, routes: &routes, sessions: &sessions, components: &components, listeners: &listeners, fixtures: &fixtures };
        let served = listener.serve(&offers, idle, stopped).await;
        let unclosed = timeout(Ready::within().into(), async {
            docker.finished().await;
            served.drain().await
        });
        let unclosed = unclosed.await.unwrap_or_default();
        let emptied = async {
            self.require(&native(&docker).await?)?;
            docker.remove_scope(self.removable(None), bound).await?;
            discard_apps(EngineHome::User(self.home), &self.scope, &docker, bound).await?;
            existing(fs_err::tokio::remove_file(self.endpoint().socket.with_extension("docker")).await)?;
            Ok::<_, DeploymentError>(())
        }
        .await;
        ended.cancel();
        let received = receiving.await.map_err(io::Error::other).flatten().map_err(DeploymentError::from);
        DeploymentError::all(unclosed.into_iter().chain(emptied.err()).chain(received.err()))
    }
}

pub(super) fn refusal(error: &DeploymentError) -> Refusal { Refusal::new(error, &Classified { class: error.class() }) }

pub(super) fn endpoint(home: EngineHome<'_>, scope: &str) -> Endpoint { Endpoint { socket: home.path(Location::Sessions).join(scope).with_added_extension("sock") } }

pub(super) async fn members(home: EngineHome<'_>, checkout: &str) -> Result<Option<usize>, DeploymentError> {
    let failed = |source: LeaseError| DeploymentError::from(source).during("ask the session process for its sessions");
    let listed = entries(home.path(Location::Directory(Directory::Session))).await?;
    let scopes = listed.iter().filter(|(_, metadata)| metadata.file_type().is_socket()).filter_map(|(path, _)| path.file_name()?.to_str()?.strip_suffix(".sock"));
    let asking = scopes.filter(|name| is_scope(name)).map(async |scope| {
        let Some(mut client) = endpoint(home, scope).connect().await.map_err(failed)? else { return Ok(Vec::new()) };
        Ok(client.status::<Status>().await.map_err(failed)?.sessions)
    });
    let sessions = join_all(asking).await.into_iter().collect::<Result<Vec<_>, DeploymentError>>()?;
    Ok(sessions.into_iter().flatten().filter(|(session, _)| session.checkout == checkout).map(|(_, occupancy)| occupancy.members).reduce(usize::saturating_add))
}

fn leased_apps(home: EngineHome<'_>, scope: &str) -> PathBuf { endpoint(home, scope).socket.with_extension("apps") }

async fn discard_app(home: EngineHome<'_>, scope: &str, docker: &Docker, session: &str, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    discard_builds(docker, home, &Project::new(NAMESPACE, session), bound).await?;
    existing(fs_err::tokio::remove_dir_all(home.path(Location::Checkout { project: session })).await)?;
    Ok(existing(fs_err::tokio::remove_dir(leased_apps(home, scope).join(session)).await).map(drop)?)
}

pub(super) async fn discard_apps(home: EngineHome<'_>, scope: &str, docker: &Docker, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let recorded = entries(leased_apps(home, scope)).await?;
    let discarding = recorded.iter().filter_map(|(path, _)| path.file_name()?.to_str()).map(|session| discard_app(home, scope, docker, session, bound));
    DeploymentError::all(join_all(discarding).await.into_iter().filter_map(Result::err))
}

pub(super) fn prefix(daemon: &str) -> String { digest_prefix(Sha256::new().chain_update(daemon.as_bytes())) }

fn digest_prefix(hash: Sha256) -> String { hash.finalize().first_chunk::<SCOPE_BYTES>().map_or_else(String::new, hex::encode) }

pub(super) fn is_scope(name: &str) -> bool { hex::decode_to_slice(name, &mut [0; 2 * SCOPE_BYTES]).is_ok() }

fn socket(docker: &Docker) -> Result<&Path, DockerError> { docker.host().local_socket().ok_or_else(|| DockerError::Missing { subject: "local Docker socket".to_owned() }) }

fn identity(id: Option<String>) -> Result<String, DockerError> { id.filter(|id| !id.is_empty()).ok_or_else(|| DockerError::Missing { subject: "daemon ID".to_owned() }) }

pub(super) async fn native(docker: &Docker) -> Result<String, DockerError> { identity(docker.clone().with_request_timeout(Ready::within().into()).api().info().await?.id) }

async fn settled(process: &SessionProcess<'_>, docker: &Docker, checkout: &str) -> Result<Option<(Lock, bool)>, DeploymentError> {
    let home = EngineHome::User(process.home);
    let Some((holding, claim)) = reclaimed(home, checkout, &claimant("end a session", Timestamp::now())).await? else { return Ok(None) };
    let settling = async {
        let bound = claim.state().checkout.as_ref().and_then(|held| held.docker.as_ref()).is_none_or(|held| held.daemon == process.daemon && held.socket == process.socket);
        OptionFuture::from(bound.then(|| settle_interrupted(docker, &claim, None, true))).await.transpose()?;
        Ok::<_, DeploymentError>(bound)
    };
    let settling = settling.await;
    claim.finish(settling).await.map(|is_bound| Some((holding, is_bound)))
}
