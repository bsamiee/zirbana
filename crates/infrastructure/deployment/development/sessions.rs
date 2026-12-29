use core::error::Error;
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
use zirbana_docker::containers::ports;
use zirbana_docker::containers::relay::Relay;
use zirbana_docker::projects::Owner;
use zirbana_docker::projects::removal::{Reaper, Scope};
use zirbana_docker::{Daemon, Docker, DockerError, Label, Project};
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, Condition, Lock};
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::pool::{Occupancy, Shared};
use zirbana_leases::server::report_ready;
use zirbana_leases::{Broker, Client, Lease, LeaseError, Member, Pool};
use zirbana_reverse_proxy::tcp::Upstream;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::{OtlpReceiver, TelemetryStore};

use crate::application::task::settle_interrupted;
use crate::development::addresses::{Listener, Routes, Started};
use crate::development::checkouts::{Records, reclaimed};
use crate::development::cleanup::{self, discard_unneeded};
use crate::development::fixtures::{Connections, Fixture, Fixtures, ResourceRequest, ServerAction};
use crate::development::settings::Settings;
use crate::development::telemetry::{Receiver, Recording, SessionValues};
use crate::development::writers::{Halted, Writers};
use crate::host::engine::Engine;
use crate::host::ownership::{Component, NAMESPACE, home_identity, labelled};
use crate::host::paths::{Directory, EngineHome, Location, SESSION_NAME};
use crate::host::{claimant, processors};
use crate::{DeploymentError, Exchange};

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
    pub(super) session: Option<SessionValues>,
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
        (self.daemon == observed).ok_or_else(|| DeploymentError::Reported(format!("Docker socket `{}` now reaches daemon `{observed}`, expected `{}`", self.socket.display(), self.daemon)))
    }

    #[must_use]
    pub fn endpoint(&self) -> Endpoint { endpoint(EngineHome::User(self.home), &self.scope) }

    #[must_use]
    pub fn owner(&self, session: &str) -> Owner { Owner { home: self.identity.clone(), engine: self.scope.clone(), session: session.to_owned() } }

    async fn connect_or_start(&self) -> Result<Client<UnixStream>, LeaseError> {
        let home = EngineHome::User(self.home);
        let start = async |report: std::os::fd::OwnedFd| {
            fs_err::tokio::create_dir_all(home.path(Location::Logs)).await?;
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
        self.endpoint().connect_or_start(Ready::within().into(), start).await
    }

    pub async fn client(&self) -> Result<Client<UnixStream>, DeploymentError> { self.connect_or_start().await.map_err(|source| DeploymentError::Session { exchange: Exchange::Start, source }) }

    pub async fn hold(&self, checkout: &str) -> Result<Client<UnixStream>, DeploymentError> { Ok(self.join::<IgnoredAny>(checkout).await?.0) }

    pub(super) async fn session(&self, checkout: &str) -> Result<(Client<UnixStream>, SessionValues), DeploymentError> { self.join(checkout).await }

    async fn join<V: DeserializeOwned>(&self, checkout: &str) -> Result<(Client<UnixStream>, V), DeploymentError> {
        let mut client = self.client().await?;
        let lease = client.acquire::<V>(&LeaseRequest::Session(SessionKey::checkout(checkout))).await;
        lease.map(|Lease { values, .. }| (client, values)).map_err(|source| DeploymentError::Session { exchange: Exchange::Hold, source })
    }

    pub(super) async fn with_resources<T>(&self, request: ResourceRequest, work: impl AsyncFnOnce(Connections) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let failed = |source| DeploymentError::Session { exchange: Exchange::Fixture, source };
        let mut client = self.client().await?;
        let Lease { handle, values: ResourceValues { connections, .. } } = client.acquire(&LeaseRequest::Fixture(request)).await.map_err(failed)?;
        DeploymentError::cleaned(work(connections).await, client.release(handle).await.map_err(failed))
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
            let relay = Box::pin(self.docker.relay(project, OtlpReceiver::PORT, self.receiver.address)).await?;
            relay.answer_to(Receiver::ALIAS).await.map(|()| relay)
        };
        match relaying.await {
            Ok(relay) => _ = vacant.insert(relay),
            Err(failure) => tracing::warn!(error = %Report::new(failure), "leased apps cannot reach the telemetry of their sessions"),
        }
    }

    async fn stop_app(&self, session: &str) {
        const WITHIN: Duration = Duration::from_secs(1);
        let running = self.docker.project_containers(&Project::new(NAMESPACE, session)).await.unwrap_or_default();
        join_all(running.iter().filter_map(|held| held.id.as_deref()).map(|id| timeout(WITHIN, self.docker.stop(id)))).await;
    }

    async fn discard_images(&self, session: &str) {
        let discarded = discard_unneeded(EngineHome::User(self.process.home), self.docker, &Project::new(NAMESPACE, session), &[], processors()).await;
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
        _ = OptionFuture::from(recording.map(Recording::finish)).await;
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
        let _holding = Lock::acquire_if_async(lock, Access::Exclusive, Condition::Exists).await?;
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
        let resumed = match relay {
            Some(relay) => relay.step_back(container).await,
            None => self.docker.launch(container).await.map(drop),
        };
        let leading = async {
            let started = self.docker.container(container).await?.ok_or_else(|| DockerError::missing(container))?;
            let endpoint = serves.and_then(|Serves { port, .. }| ports::endpoint(&started, port, IpAddr::is_loopback));
            endpoint.into_iter().for_each(|endpoint| self.routes.direct(process, Upstream::At(endpoint)));
            Ok::<_, DeploymentError>(())
        };
        DeploymentError::cleaned(resumed.map_err(DeploymentError::from), leading.await)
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
    Listener { member: Option<Member<'offers, Listeners>>, lingers: bool },
    Paused(Option<Halted>),
    Relay(Option<Relay>),
    Fixture { fixture: Box<Fixture<'offers, 'process>>, app: Option<Member<'offers, Sessions<'process>>>, _servers: Member<'offers, Sessions<'process>> },
}

impl<'offers, 'process> Broker for Offers<'offers, 'process> {
    type Request = LeaseRequest;
    type Resource = Resource<'offers, 'process>;
    type Values = LeaseValues;
    type Action = LeaseAction;
    type Status = Status;
    type Error = DeploymentError;

    async fn acquire(&self, request: LeaseRequest, departed: impl Future<Output = ()>) -> Result<(Self::Resource, LeaseValues), DeploymentError> {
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
                Ok((Resource::Listener { member: Some(listener), lingers }, LeaseValues::Listener(published)))
            }
            LeaseRequest::Pause => Ok((Resource::Paused(None), LeaseValues::Pause(()))),
            LeaseRequest::Relay { checkout, alias, port, target } => {
                let project = Project { owner: Some(process.owner(&checkout)), ..Project::new(NAMESPACE, checkout) };
                let relay = Box::pin(docker.relay(&project, port, target)).await?;
                relay.answer_to(&alias).await?;
                Ok((Resource::Relay(Some(relay)), LeaseValues::Relay(())))
            }
            LeaseRequest::Fixture(request) => {
                let servers = self.join(SessionKey::checkout(FIXTURES)).await?;
                let recording = request.session.as_deref().map(|session| fs_err::tokio::create_dir_all(leased_apps(EngineHome::User(process.home), &process.scope).join(session)));
                OptionFuture::from(recording).await.transpose()?;
                let app = OptionFuture::from(request.session.as_deref().map(|session| self.join(SessionKey::checkout(session)))).await.transpose()?;
                let (fixture, connections) = Box::pin(fixtures.lease(&request, departed)).await?;
                _ = OptionFuture::from(app.as_ref().map(|_| self.sessions.shared().expose_receiver(FIXTURES, &fixtures.servers.shared().project))).await;
                let session = app.as_deref().cloned();
                Ok((Resource::Fixture { fixture: Box::new(fixture), app, _servers: servers }, LeaseValues::Fixture(ResourceValues { connections, session })))
            }
        }
    }

    async fn perform(&self, leased: &mut Self::Resource, action: LeaseAction) -> Result<(), DeploymentError> {
        match (leased, action) {
            (Resource::Listener { member: Some(listener), .. }, LeaseAction::Direct(upstream)) => {
                self.routes.direct(listener.key(), upstream);
                Ok(())
            }
            (Resource::Paused(halted), LeaseAction::Halt(writers)) => {
                *halted = Some(writers.halt(self.docker, self.process.home).await?);
                Ok(())
            }
            (Resource::Fixture { fixture, .. }, LeaseAction::Server(action)) => self.fixtures.operate(fixture, action).await,
            (_, LeaseAction::Direct(_)) => Err(DeploymentError::Reported("only the address of a process can lead elsewhere".to_owned())),
            (_, LeaseAction::Halt(_)) => Err(DeploymentError::Reported("only a pause can halt what writes in a checkout".to_owned())),
            (_, LeaseAction::Server(_)) => Err(DeploymentError::Reported("only a fixture has servers to stop, crash or start".to_owned())),
        }
    }

    async fn release(&self, resource: &mut Self::Resource) -> Result<(), DeploymentError> {
        match resource {
            Resource::Session { .. } | Resource::Component { .. } => Ok(()),
            Resource::Listener { member, lingers } => OptionFuture::from(member.take_if(|_| !*lingers).map(Member::leave)).await.unwrap_or(Ok(())),
            Resource::Substitute(substitution) => self.components.shared().step_back(substitution).await,
            Resource::Paused(halted) => OptionFuture::from(halted.take().map(|halted| halted.resume(self.process.home))).await.unwrap_or(Ok(())),
            Resource::Relay(relay) => Ok(OptionFuture::from(relay.take().map(Relay::close)).await.transpose().map(drop)?),
            Resource::Fixture { fixture, app, .. } => {
                let ended = OptionFuture::from(app.take().map(|app| self.end_app(app))).await.unwrap_or(Ok(()));
                DeploymentError::cleaned(ended, self.fixtures.release(fixture).await)
            }
        }
    }

    fn status(&self) -> Status { Status { sessions: self.sessions.status().into_iter().collect(), substituted: self.routes.substituted() } }

    fn is_settled(&self) -> bool { self.sessions.is_settled() && self.components.is_settled() && self.listeners.is_settled() && self.fixtures.servers.is_settled() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl SessionProcess<'_> {
    pub async fn serve(&self, grace: Duration, idle: Duration, reaper: bool, report: impl Write, shutdown: impl Future<Output = ()>) -> Result<(), DeploymentError> {
        let bound = processors();
        let failed = |source| DeploymentError::Session { exchange: Exchange::Serve, source };
        let listening = async {
            let docker = Docker::connect(zirbana_docker::Host::socket(&self.socket))?;
            self.require(&native(&docker).await?)?;
            let claim = self.endpoint().claim().map_err(failed)?;
            self.remember().await?;
            let scope = self.removable(None);
            let other = cleanup::collect_sessions([(&self.daemon, &docker)], EngineHome::User(self.home), bound);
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
            Ok::<_, DeploymentError>((claim.bind().map_err(failed)?, Receiver::listen(EngineHome::User(self.home))?, docker, running))
        };
        let listening = listening.await;
        let reported = report_ready(report, listening.as_ref().map(|_| ()).map_err(|error| error as &dyn Error));
        let (listener, (receiver, incoming), docker, mut running) = listening?;
        reported.map_err(failed)?;
        let routes = Routes::default();
        let (store, ended) = (TelemetryStore::new(&receiver.history), CancellationToken::new());
        let receiving = OtlpReceiver::new(store.clone(), Limits::default(), []).serve(incoming, ended.clone().cancelled_owned());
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
        let _claim = tokio::select! {
            claim = listener.serve(&offers, idle, stopped) => claim,
            never = sessions.expire() => never,
            never = components.expire() => never,
            never = listeners.expire() => never,
            never = fixtures.servers.expire() => never,
        };
        let unclosed = timeout(Ready::within().into(), async {
            docker.finished().await;
            let unclosed = [listeners.drain().await, components.drain().await, fixtures.servers.drain().await, sessions.drain().await];
            unclosed.into_iter().flatten().collect::<Vec<_>>()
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

pub(super) fn endpoint(home: EngineHome<'_>, scope: &str) -> Endpoint { Endpoint { socket: home.path(Location::Sessions).join(scope).with_added_extension("sock") } }

pub(super) async fn members(home: EngineHome<'_>, checkout: &str) -> Result<Option<usize>, DeploymentError> {
    let failed = |source| DeploymentError::Session { exchange: Exchange::Hold, source };
    let listed = cleanup::entries(home.path(Location::Directory(Directory::Session))).await?;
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
    discard_unneeded(home, docker, &Project::new(NAMESPACE, session), &[], bound).await?;
    existing(fs_err::tokio::remove_dir_all(home.path(Location::Checkout { project: session })).await)?;
    Ok(existing(fs_err::tokio::remove_dir(leased_apps(home, scope).join(session)).await).map(drop)?)
}

pub(super) async fn discard_apps(home: EngineHome<'_>, scope: &str, docker: &Docker, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let recorded = cleanup::entries(leased_apps(home, scope)).await?;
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
