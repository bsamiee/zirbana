use core::num::NonZero;
use core::time::Duration;
use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, nonpoison};

use backon::{ConstantBuilder, ExponentialBuilder, Retryable};
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use rand::{RngExt, rand_core::UnwrapErr, rngs::SysRng};
use reqwest::Client;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection};
use tokio::sync::Mutex;
use tokio::time::{Instant, timeout};
use tokio_util::sync::CancellationToken;
use url::Host;
use zirbana::View;
use zirbana::app::App;
use zirbana::app::process::Lifecycle;
use zirbana::app::source::{Image, Source};
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::errors::InvalidValue;
use zirbana::hosting::{SelfHostedService, ServiceKind};
use zirbana::local::Local;
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::ResourceOptions;
use zirbana::resource::Request;
use zirbana::resource::connection::Property;
use zirbana::resource::queue::{Queue, Receive, Received};
use zirbana::resource::stream::Stream;
use zirbana::values::SettingValue;
use zirbana_docker::containers::Container;
use zirbana_docker::ports::{lasting, reserve};
use zirbana_docker::projects::plan::Desired;
use zirbana_docker::{ContainerSpec, DockerError, ProjectClient, Resource};
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_leases::LeaseError;
use zirbana_leases::pool::{Member, Pool, Shared};
use zirbana_placement::catalog::{ServiceEngine, interface};
use zirbana_placement::services::{Instance, NativeNames, reverse_proxy};
use zirbana_postgres::docker::{PoolerConfiguration, Storage};
use zirbana_postgres::installation::{POOLER, PORT};
use zirbana_postgres::pgbouncer::{PoolerLimits, Routes};
use zirbana_postgres::roles::connection_limits::{Capacity, ConnectionLimits};
use zirbana_postgres::schema::read;
use zirbana_postgres::{PostgresError, ServerSpec};
use zirbana_state::records::Fingerprint;

use super::values::{LocalValues, Reader};
use crate::definition::Language;
use crate::definition::target::local_intent;
use crate::definition::values::Values;
use crate::host::ownership::Component;
use crate::host::paths::EngineHome;
use crate::services::postgres::queues::MessageExchange;
use crate::services::postgres::queues::relays::{Relay, finish};
use crate::services::postgres::recorded_databases;
use crate::services::postgres::schemas::{DeclaredSchema, SchemaInputs};
use crate::services::traefik::Overwrites;
use crate::services::{ServiceHost, ServiceTarget, issued, own_proxy, postgres};
use crate::state::Snapshot;
use crate::state::checkouts::Records;
use crate::state::record::{self, Cluster, ListeningPort, Location, MemberRecord, Record, assign_ports};
use crate::{DeploymentError, FailureClass, during};

// --- [MODULES] -------------------------------------------------------------------------

pub mod holder;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct LocalServices {
    pub self_hosted: BTreeSet<SelfHostedService>,
    pub postgres: BTreeMap<String, SettingValue>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct ResourceRequest {
    directory: PathBuf,
    document: Document,
    isolation: Isolation,
}

impl ResourceRequest {
    pub(super) fn new(
        name: Name,
        directory: PathBuf,
        apps: &BTreeMap<Name, BTreeMap<Key, Request>>,
        isolation: Isolation,
        LocalServices { self_hosted, postgres }: LocalServices,
    ) -> Result<Self, DeploymentError> {
        let requests = || apps.values().flat_map(BTreeMap::values);
        let sent = requests().filter_map(|request| request.try_as_queue_ref()?.name.clone()).collect::<BTreeSet<_>>();
        let paired = &sent & &requests().filter_map(|request| Some(request.try_as_receive_ref()?.queue.name.clone())).collect::<BTreeSet<_>>();
        let source = Source::Image(Image { reference: ServiceEngine::Postgres.image().clone() });
        let apps = apps.iter().map(|(name, resources)| App { id: name.clone().into(), source: source.clone(), resources: isolated(resources, &paired), .. });
        let document = Document::new(name);
        let environment = Environment { postgres, self_hosted, ..document.local.environment };
        let document = Document { local: Local { environment, ..document.local }, apps: apps.collect(), ..document };
        Ok(Self { directory, document: document.compile()?, isolation })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Isolation {
    #[default]
    Shared,
    Own,
}

// --- [SERVERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Operation {
    Stop,
    Crash,
    Start,
}

impl Operation {
    async fn perform(self, docker: &ProjectClient, container: &str) -> Result<Option<Container>, DockerError> {
        match self {
            Self::Stop => docker.stop(container).await.map(|()| None),
            Self::Crash => docker.kill(container).await.map(|()| None),
            Self::Start => {
                let started = docker.relaunch(container).await?;
                docker.wait_ready(&started).await.map(|()| Some(started))
            }
        }
    }
}

pub(super) struct Server {
    record: Record,
    container: String,
    containers: Vec<NEVec<ContainerSpec>>,
    host: ServiceHost<'static>,
    granted: nonpoison::Mutex<BTreeMap<Name, (record::Instance, PoolerLimits)>>,
    pooled: Mutex<Option<BTreeMap<Name, (record::Instance, PoolerLimits)>>>,
}

pub(super) struct Servers<'process> {
    pub(super) docker: ProjectClient,
    pub(super) home: EngineHome<'process>,
    pub(super) ports: nonpoison::Mutex<BTreeMap<Name, BTreeSet<NonZero<u16>>>> = nonpoison::Mutex::new(BTreeMap::new()),
}

impl Servers<'_> {
    const fn target<'target>(&'target self, stored: MemberRecord<'target>) -> ServiceTarget<'target> { ServiceTarget { docker: &self.docker, stored } }

    async fn open(&self, source: &Instance, isolation: Isolation) -> Result<Arc<Server>, DeploymentError> {
        let is_taken = |failure: &DeploymentError| failure.causes().all(|cause| cause.find().and_then(DockerError::allocated_port).is_some());
        let opening = || Box::pin(self.opened(source, isolation));
        opening.retry(ConstantBuilder::default().with_delay(Duration::ZERO)).when(is_taken).await
    }

    async fn admit(&self, server: &Server, fixture: &Name, granted: (record::Instance, PoolerLimits)) -> Result<(), DeploymentError> {
        server.granted.lock().insert(fixture.clone(), granted);
        self.pool(server).await
    }

    async fn withdraw(&self, server: &Server, LeasedServers { document, record, .. }: &LeasedServers, instance: &Instance) -> Result<(), DeploymentError> {
        server.granted.lock().remove(&document.backend);
        match self.docker.container(&server.container).await? {
            Some(held) if held.is_running() =>
                DeploymentError::collected(self.target(record.member(instance.name(), None)?).discard(instance.shares.iter().map(|share| share.native_name.as_str()).collect()).await.into_values()),
            Some(_) | None => Ok(()),
        }
    }

    async fn opened(&self, source: &Instance, isolation: Isolation) -> Result<Arc<Server>, DeploymentError> {
        let docker = &self.docker;
        let front = interface(source.category).is_proxied.then(|| Ok::<_, DeploymentError>(Instance { name: own_proxy(source.name())?, ..reverse_proxy(None, |engine| engine) })).transpose()?;
        let sources = iter::once(Instance { shares: Vec::new(), ..source.clone() }).chain(front).collect::<Vec<_>>();
        let mut record = issued(Record::default(), &sources)?;
        let installation = source.postgres_installation().map_err(postgres::invalid(source.name()))?;
        let recorded = Records::read(self.home).await?.0.ports;
        let taken = self.ports.lock().iter().filter(|(name, _)| *name != source.name()).flat_map(|(_, ports)| ports).copied().chain(recorded).collect();
        let pooler = (source.hosting == ServiceEngine::Postgres).then_some(ListeningPort::Pooler);
        let listening = source.hosting.port().into_iter().map(ListeningPort::Server).chain(pooler).map(|listening| (source.name().clone(), listening));
        let (assigned, reserved) = assign_ports(&BTreeMap::new(), listening, &BTreeSet::new(), &BTreeSet::new(), lasting(&taken), async |port| reserve([port])).await?;
        self.ports.lock().insert(source.name().clone(), assigned.values().copied().collect());
        record.record_ports(None, assigned);
        if let Some((held, installation)) = record.instances.get_mut(source.name()).zip(installation) {
            held.cluster = Some(Cluster { installation, system: None });
        }
        let overwrites = if is_locked(source) { Overwrites::Refused } else { Overwrites::Allowed };
        let fronts = record.fronts(None, overwrites, |_| true);
        let storage = match isolation {
            Isolation::Shared => Storage::Memory,
            Isolation::Own => Storage::Unsynced,
        };
        let host = ServiceHost { gateway: docker.daemon().await?.gateway, storage, .. };
        let containers = record.instances.keys().map(|name| {
            let target = self.target(record.member(name, None)?);
            Ok::<_, DeploymentError>(nev![target.service(&ServiceHost { fronts: &fronts, ..host })?.container])
        });
        let containers = containers.collect::<Result<Vec<_>, _>>()?;
        drop(reserved);
        let subject = docker.project.container_name(source.name());
        let container = self.start(&containers).await?.remove(&Resource::Container(subject.clone())).ok_or(DockerError::Missing { subject })?;
        let server = Server { record, container, containers, host, granted: nonpoison::Mutex::default(), pooled: Mutex::default() };
        self.pool(&server).await?;
        Ok(Arc::new(server))
    }

    async fn start(&self, containers: &[NEVec<ContainerSpec>]) -> Result<BTreeMap<Resource, String>, DeploymentError> {
        Ok(Box::pin(self.docker.converge(&Desired { containers: containers.to_vec(), keeps_undeclared: true, .. })).await?)
    }

    async fn pool(&self, Server { record, host, granted, pooled, .. }: &Server) -> Result<(), DeploymentError> {
        let place = record.servers().find_map(|stored| Some((stored, stored.instance.poolers.get(&Location::Local)?.port)));
        let Some((stored, port)) = place else { return Ok(()) };
        let mut pooled = pooled.lock().await;
        let granted = granted.lock().clone();
        pooled.take_if(|former| *former != granted);
        if pooled.is_some() {
            return Ok(());
        }
        let unused = ConnectionLimits::divide(&ServerSpec { .. }, Capacity::default(), NonZero::<usize>::MIN).pooler(|_| true);
        let limits = granted.values().fold(unused, |all, (_, own)| PoolerLimits { clients: all.clients.min(own.clients), users: all.users.into_iter().chain(own.users.clone()).collect() });
        let instances = || granted.values().map(|(instance, _)| instance);
        let routes = Routes::fixed(instances().flat_map(recorded_databases), &Host::Domain(stored.name.to_string()), PORT);
        let used = instances().flat_map(|instance| &instance.logins).filter(|(role, _)| limits.users.contains_key(*role));
        let logins = used.filter_map(|(role, login)| Some((role.clone(), SecretString::clone(&login.current().try_as_password_ref()?.password)))).collect();
        Box::pin(host.open_pooler(&self.docker, stored, port, &PoolerConfiguration { logins, limits, routes, .. })).await?;
        *pooled = Some(granted);
        Ok(())
    }
}

impl Shared for Servers<'_> {
    type Key = Name;
    type Value = Arc<Server>;
    type Error = DeploymentError;

    async fn recycle(&self, server: &Arc<Server>) -> Result<Option<Arc<Server>>, DeploymentError> {
        let pooled = server.record.pooler_units(&self.docker.project, |_| true);
        let names = server.containers.iter().flat_map(|set| set.iter()).map(|spec| spec.name.clone()).chain(pooled);
        let observed = join_all(names.map(async |name| self.docker.container(&name).await)).await.into_iter().collect::<Result<Vec<_>, DockerError>>()?;
        let running = observed.iter().map(|held| held.as_ref().filter(|held| held.is_running()).map(|held| held.id.as_str())).collect::<Vec<_>>();
        match (running.contains(&Some(server.container.as_str())), running.contains(&None)) {
            (false, _) => Ok(None),
            (true, false) => Ok(Some(Arc::clone(server))),
            (true, true) => {
                self.start(&server.containers).await?;
                *server.pooled.lock().await = None;
                self.pool(server).await.map(|()| Some(Arc::clone(server)))
            }
        }
    }

    async fn close(&self, name: &Name, _: Option<&Arc<Server>>) -> Result<(), DeploymentError> {
        let docker = &self.docker;
        let (parts, unit) = ([name.clone(), own_proxy(name)?], docker.project.container_name(name));
        let listed = docker.summaries().await?;
        let own = listed.iter().filter(|held| matches!(Component::read(held.labels.as_ref()), Some(Component::Service { instance, .. }) if parts.contains(&instance)));
        let removed = join_all(own.filter_map(|held| held.id.as_deref()).map(|id| docker.remove(id))).await;
        DeploymentError::all(removed.into_iter().filter_map(Result::err).map(DeploymentError::from))?;
        self.ports.lock().remove(name);
        let network = docker.network(&unit).await?.and_then(|held| held.id);
        Ok(OptionFuture::from(network.as_deref().map(|id| docker.remove_network(&unit, id))).await.transpose().map(drop)?)
    }
}

// --- [LEASES]

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct LeasedServers {
    pub(super) document: Document,
    pub(super) instances: Vec<Instance>,
    pub(super) record: Record,
}

impl LeasedServers {
    pub(super) fn view(&self) -> View<'_> { View::local(&self.document) }

    pub(super) fn values<'held>(&'held self, view: &'held View<'held>) -> LocalValues<'held> {
        let Self { document, instances, record } = self;
        LocalValues::new(Values { view, secrets: const { &BTreeMap::new() } }, Reader::Program, &document.apps, instances, record, BTreeMap::new())
    }
}

pub(super) struct Fixture<'pool, 'process> {
    pool: &'pool Pool<Servers<'process>>,
    isolation: Isolation,
    servers: BTreeMap<Name, Member<'pool, Servers<'process>>>,
    pub(super) leased: LeasedServers,
    relays: Vec<OutboxRelay>,
}

impl<'pool, 'process> Fixture<'pool, 'process> {
    pub(super) async fn lease(pool: &'pool Pool<Servers<'process>>, ResourceRequest { directory, document, isolation }: ResourceRequest, departed: CancellationToken) -> Result<Self, DeploymentError> {
        let (shared, name) = (pool.shared(), &document.backend);
        let requested = local_intent(&document, &NativeNames { prefix: Some(name.clone()), ..NativeNames::default() })?.resources.instances.into_iter();
        let instances = place(requested.filter(|instance| instance.category != ServiceKind::ReverseProxy), (isolation == Isolation::Own).then_some(name))?;
        let root = source_root(&directory, shared.home).await?;
        let inputs = SchemaInputs::capture(async |folder: &Path| read(&root.join(folder)).await.map(Arc::new), DeclaredSchema::served(&instances), shared.docker.concurrency).await;
        DeploymentError::all(inputs.unread().map(|(owner, failure)| failure.at(owner)))?;

        let joining = instances.iter().map(async |instance| {
            let member = pool.join(instance.name.clone(), async || shared.open(instance, isolation).await).await?;
            Ok::<_, DeploymentError>((instance.name.clone(), member))
        });
        let joined = departed.run_until_cancelled(join_all(joining)).await.ok_or_else(|| DeploymentError::from(LeaseError::Closed).during("wait for the servers of a fixture"))?;
        let servers = DeploymentError::collected::<_, BTreeMap<_, _>>(joined)?;
        if instances.is_empty() {
            drop(shared.docker.ensure_network(shared.docker.project.network()).await?);
        }

        let started = Record { instances: servers.values().flat_map(|server| server.record.instances.clone()).collect() };
        let record = issued(started, &instances)?;
        let mut fixture = Self { pool, isolation, servers, leased: LeasedServers { document, instances, record }, relays: Vec::new() };
        let filling = async {
            let LeasedServers { document, instances, record } = &fixture.leased;
            let exchange = MessageExchange::new(instances, &Snapshot::default());
            let granting = instances.iter().filter_map(|instance| Some((instance, fixture.servers.get(instance.name())?))).map(async |(instance, server)| {
                let stored = record.member(instance.name(), None)?;
                let limits = Box::pin(shared.target(stored).grant(instance, &inputs, &exchange)).await?;
                shared.admit(server, &document.backend, (stored.instance.clone(), limits)).await
            });
            DeploymentError::settled::<_, ()>(granting).await?;
            Relay::local(&exchange, &BTreeSet::new(), record)
        };
        match filling.await {
            Ok(relays) => Ok(Self { relays, ..fixture }),
            Err(failure) => DeploymentError::cleaned(Err(failure), fixture.release().await),
        }
    }

    pub(super) async fn operate(&self, app: &Name, resource: &Key, operation: Operation) -> Result<(), DeploymentError> {
        let view = self.leased.view();
        let connection = self.leased.document.apps.find(app).map(|app| self.leased.values(&view).connection(app, resource)).transpose()?.flatten();
        let leased = connection.and_then(|(name, connection)| Some((name, self.servers.get(name)?, connection)));
        let (name, server, connection) = leased.ok_or_else(|| DeploymentError::refused(resource, "this fixture does not lease it"))?;
        (self.isolation == Isolation::Own).ok_or_else(|| DeploymentError::refused(name, "other fixtures use this server too. Lease one with `instance` set to `own`"))?;
        match operation.perform(&self.pool.shared().docker, &server.container).await? {
            Some(_) => answers(&connection).await.map_err(during(format_args!("wait for `{resource}` after its start"))),
            None => Ok(()),
        }
    }

    pub(super) async fn release(&mut self) -> Result<(), DeploymentError> {
        let Self { pool, isolation, servers, leased, relays } = self;
        let relayed = finish(mem::take(relays), Ok(())).await;
        let joined = leased.instances.iter().filter_map(|instance| Some((instance, servers.remove(instance.name())?))).collect::<Vec<_>>();
        let leaving = joined.into_iter().map(async |(instance, server)| match isolation {
            Isolation::Own => server.leave().await.map_err(|failure| (None, failure)),
            Isolation::Shared => pool.shared().withdraw(&server, leased, instance).await.map_err(|failure| (Some((instance.name().clone(), server)), failure)),
        });
        let (left, failures): (Vec<_>, Vec<_>) = join_all(leaving).await.into_iter().filter_map(Result::err).unzip();
        servers.extend(left.into_iter().flatten());
        DeploymentError::cleaned(relayed, DeploymentError::all(failures))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn random_name() -> Result<Name, InvalidValue> { format!("f{:08x}", UnwrapErr(SysRng).random::<u32>()).parse() }

fn isolated(resources: &BTreeMap<Key, Request>, paired: &BTreeSet<Name>) -> BTreeMap<Key, Request> {
    let leased = |database: Option<Key>| database.filter(|key| resources.contains_key(key));
    let own = resources.iter().map(|(key, request)| {
        let own = match request.clone().managed(ResourceOptions { .. }) {
            Request::Queue(queue) => Queue { name: queue.name.filter(|name| paired.contains(name)), database: leased(queue.database), ..queue }.into(),
            Request::Receive(Receive { queue: Received { name, keep, message, .. }, database }) if !paired.contains(&name) => Queue { keep, message, database: leased(database), .. }.into(),
            Request::Receive(receive) => Receive { database: leased(receive.database.clone()), ..receive }.into(),
            Request::Stream(stream) => Stream { database: leased(stream.database.clone()), ..stream }.into(),
            other @ (Request::Bucket(_) | Request::Postgres(_) | Request::Cache(_) | Request::Kv(_) | Request::Identity(_) | Request::Process(_)) => other,
        };
        (key.clone(), own)
    });
    own.collect()
}

async fn source_root(directory: &Path, home: EngineHome<'_>) -> Result<PathBuf, DeploymentError> {
    let (working, definition) = Language::project_at(directory).await?;
    let None = definition else { return Ok(working) };
    let (Records { projects, .. }, _) = Records::read(home).await?;
    let folders = projects.iter().map(|(_, checkout)| Path::new(&checkout.folder)).collect::<BTreeSet<_>>();
    Ok(working.ancestors().find(|ancestor| folders.contains(ancestor)).unwrap_or(&working).to_owned())
}

fn place(requested: impl IntoIterator<Item = Instance>, tenant: Option<&Name>) -> Result<Vec<Instance>, DeploymentError> {
    let placed = requested.into_iter().map(|instance| {
        let installation = instance.postgres_installation().map_err(postgres::invalid(instance.name()))?;
        let claim = Fingerprint::of(&(instance.category, instance.hosting, instance.hosting.image(), &installation, &instance.settings, is_locked(&instance), tenant))?;
        let name = Name::derived(&zirbana_placement::catalog::instance(instance.category), &claim.to_string(), Some(POOLER))?;
        Ok(Instance { name, declared: None, ..instance })
    });
    let placed = placed.collect::<Result<Vec<_>, DeploymentError>>()?;
    let merged = placed.into_iter().into_grouping_map_by(|instance| instance.name.clone()).reduce(|mut held, _, next| {
        held.shares.extend(next.shares);
        held
    });
    Ok(merged.into_values().collect())
}

async fn answers(address: &BTreeMap<Property, String>) -> Result<(), DeploymentError> {
    const ANSWER: Duration = Duration::from_secs(5);
    let (client, deadline) = (Client::builder().no_proxy().build().map_err(unavailable)?, Instant::now() + Duration::from(Lifecycle::START_TIMEOUT));
    let asking = async || {
        let asked = async {
            match (address.get(&Property::PoolUrl), address.get(&Property::Endpoint)) {
                (Some(pool), _) => Ok(async { PgConnection::connect(pool).await?.ping().await }.await.map_err(PostgresError::from)?),
                (None, Some(store)) => {
                    let answer = client.get(store).send().await.map_err(unavailable)?;
                    let refused = answer.status().is_server_error().then(|| answer.error_for_status());
                    refused.transpose().map(drop).map_err(unavailable)
                }
                (None, None) => Ok(()),
            }
        };
        let silent = |_| DeploymentError::reported(FailureClass::Unavailable, format!("the server gave no answer within {ANSWER:?}"));
        timeout(ANSWER, asked).await.map_err(silent).flatten()
    };
    let pauses = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_millis(250)).with_jitter().without_max_times();
    asking.retry(pauses).when(|_| Instant::now() < deadline).await
}

fn unavailable(source: reqwest::Error) -> DeploymentError { DeploymentError::reported(FailureClass::Unavailable, source.without_url()) }
fn is_locked(instance: &Instance) -> bool { instance.shares.iter().any(|share| share.kind.try_as_bucket_ref().is_some_and(|policy| policy.lock)) }
