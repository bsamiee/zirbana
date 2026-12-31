use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, nonpoison};

use backon::{ConstantBuilder, ExponentialBuilder, Retryable};
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use reqwest::Client;
use secrecy::SecretString;
use sqlx::{Connection, PgConnection};
use tokio::sync::Mutex;
use tokio::time::timeout;
use url::Host;
use zirbana::app::process::Ready;
use zirbana::names::Name;
use zirbana::resource::connection::Property;
use zirbana_docker::ports::{lasting, reserve};
use zirbana_docker::projects::plan::Desired;
use zirbana_docker::{ContainerSpec, DockerError, ProjectClient, Resource};
use zirbana_leases::pool::Shared;
use zirbana_placement::catalog::{ServiceEngine, interface};
use zirbana_placement::services::{Instance, reverse_proxy};
use zirbana_postgres::docker::{PoolerConfiguration, Storage};
use zirbana_postgres::installation::{POOLER, PORT};
use zirbana_postgres::pgbouncer::{PoolerLimits, Routes};
use zirbana_postgres::roles::connection_limits::{Capacity, ConnectionLimits};
use zirbana_postgres::{PostgresError, ServerSpec};
use zirbana_state::records::Fingerprint;

use super::{Isolation, LeasedServers};
use crate::host::ownership::{Component, ServiceRole};
use crate::host::paths::EngineHome;
use crate::services::containers::ServiceHost;
use crate::services::poolers::Opening;
use crate::services::postgres::recorded_databases;
use crate::services::traefik::Overwrites;
use crate::services::{ServiceTarget, Terms, issued, own_proxy, postgres};
use crate::state::checkouts::Records;
use crate::state::record::{self, Cluster, Engine, InstanceRecord, ListeningPort, Location, MemberRecord, Record, assign_ports};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const ANSWER: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

pub(in crate::development) struct Server {
    pub(super) record: Record,
    pub(super) container: String,
    containers: Vec<NEVec<ContainerSpec>>,
    host: ServiceHost<'static>,
    granted: nonpoison::Mutex<BTreeMap<Name, (record::Instance, PoolerLimits)>>,
    pooled: Mutex<Option<BTreeMap<Name, (record::Instance, PoolerLimits)>>>,
}

impl From<Isolation> for Storage {
    fn from(isolation: Isolation) -> Self {
        match isolation {
            Isolation::Shared => Self::Memory,
            Isolation::Own => Self::Unsynced,
        }
    }
}

pub(in crate::development) struct Servers<'process> {
    pub(in crate::development) docker: ProjectClient,
    pub(in crate::development) home: EngineHome<'process>,
    pub(in crate::development) ports: nonpoison::Mutex<BTreeMap<Name, BTreeSet<NonZero<u16>>>> = nonpoison::Mutex::new(BTreeMap::new()),
}

impl Servers<'_> {
    pub(super) const fn target<'target>(&'target self, stored: MemberRecord<'target>) -> ServiceTarget<'target> { ServiceTarget { docker: &self.docker, stored } }

    pub(super) async fn open(&self, source: &Instance, isolation: Isolation) -> Result<Arc<Server>, DeploymentError> {
        let is_taken = |failure: &DeploymentError| failure.causes().all(|cause| cause.find().and_then(DockerError::allocated_port).is_some());
        let opening = || Box::pin(self.opened(source, isolation));
        opening.retry(ConstantBuilder::default().with_delay(Duration::ZERO)).when(is_taken).await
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
        let listening = source.hosting.ports().iter().copied().map(ListeningPort::Server).chain(pooler).map(|listening| (source.name().clone(), listening));
        let (assigned, reserved) = assign_ports(&BTreeMap::new(), listening, &BTreeSet::new(), &BTreeSet::new(), lasting(&taken), async |port| reserve([port])).await?;
        self.ports.lock().insert(source.name().clone(), assigned.values().copied().collect());
        record.record_ports(None, assigned);
        if let Some((held, installation)) = record.instances.get_mut(source.name()).and_then(|held| held.ownership.as_deref_mut()).zip(installation) {
            held.engine = Engine::Postgres(Some(Cluster { installation, system: None }));
        }
        let overwrites = if is_locked(source) { Overwrites::Refused } else { Overwrites::Allowed };
        let fronts = record.fronts(None, overwrites, |_| true);
        let host = ServiceHost { gateway: docker.daemon().await?.gateway, storage: isolation.into(), .. };
        let containers = record.instances.keys().map(|name| {
            let target = self.target(record.member(name, None)?);
            Ok::<_, DeploymentError>(nev![target.service(&ServiceHost { fronts: &fronts, ..host }, Terms { .. })?.container])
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

    // --- [POOLERS]

    async fn pool(&self, Server { record, host, granted, pooled, .. }: &Server) -> Result<(), DeploymentError> {
        let place = record.instances.iter().find_map(|(name, instance)| Some((InstanceRecord { name, instance }, instance.poolers.get(&Location::Local)?.port)));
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
        let opening = Opening { docker: &self.docker, stored, port, host: *host, .. };
        Box::pin(opening.run(&PoolerConfiguration { logins, limits, routes, .. })).await?;
        *pooled = Some(granted);
        Ok(())
    }

    pub(super) async fn admit(&self, server: &Server, fixture: &Name, granted: (record::Instance, PoolerLimits)) -> Result<(), DeploymentError> {
        server.granted.lock().insert(fixture.clone(), granted);
        self.pool(server).await
    }

    // --- [LEASES]

    pub(super) async fn withdraw(&self, server: &Server, LeasedServers { document, record, .. }: &LeasedServers, instance: &Instance) -> Result<(), DeploymentError> {
        server.granted.lock().remove(&document.backend);
        match self.docker.container(&server.container).await? {
            Some(held) if held.is_running() => self.target(record.member(instance.name(), None)?).withdraw(instance).await,
            Some(_) | None => Ok(()),
        }
    }
}

impl Shared for Servers<'_> {
    type Key = Name;
    type Value = Arc<Server>;
    type Error = DeploymentError;

    async fn recycle(&self, server: &Arc<Server>) -> Result<Option<Arc<Server>>, DeploymentError> {
        let pooled = server.record.instances.iter().filter(|(_, held)| !held.poolers.is_empty()).map(|(name, _)| ServiceRole::Pooler.container_name(&self.docker.project, name));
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn place(requested: impl IntoIterator<Item = Instance>, tenant: Option<&Name>) -> Result<Vec<Instance>, DeploymentError> {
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

pub(super) async fn answers(address: &BTreeMap<Property, String>) -> Result<(), DeploymentError> {
    let client = Client::builder().no_proxy().build().map_err(unavailable)?;
    let asking = async || match (address.get(&Property::PoolUrl), address.get(&Property::Endpoint)) {
        (Some(pool), _) => {
            let asked = async { PgConnection::connect(pool).await?.ping().await };
            Ok::<_, DeploymentError>(timeout(ANSWER, asked).await.map_err(|_| silent("PgBouncer"))?.map_err(PostgresError::from)?)
        }
        (None, Some(store)) => {
            let answer = timeout(ANSWER, client.get(store).send()).await.map_err(|_| silent("the object store"))?.map_err(unavailable)?;
            let refused = answer.status().is_server_error().then(|| answer.error_for_status());
            refused.transpose().map(drop).map_err(unavailable)
        }
        (None, None) => Ok(()),
    };
    let mut unanswered = None;
    let pauses = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_millis(250)).with_jitter().without_max_times();
    let answering = asking.retry(pauses).notify(|failure, _| unanswered = Some(failure.to_string()));
    let answered = timeout(Ready::within().into(), answering).await;
    let expired = |_| DeploymentError::reported(FailureClass::Unavailable, iter::chain([format!("the server gave no answer within {}", Ready::within())], unanswered).join(": "));
    answered.map_err(expired).flatten()
}

fn silent(server: &str) -> DeploymentError { DeploymentError::reported(FailureClass::Unavailable, format!("{server} did not answer a request within {ANSWER:?}")) }

fn unavailable(source: reqwest::Error) -> DeploymentError { DeploymentError::reported(FailureClass::Unavailable, source.without_url()) }

fn is_locked(instance: &Instance) -> bool { instance.shares.iter().any(|share| share.kind.try_as_bucket_ref().is_some_and(|policy| policy.lock)) }
