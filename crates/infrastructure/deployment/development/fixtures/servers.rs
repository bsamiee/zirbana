use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;
use std::path::Path;
use std::sync::{Arc, nonpoison};

use backon::{ConstantBuilder, ExponentialBuilder, Retryable};
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use nonempty_collections::NEVec;
use reqwest::Client;
use sqlx::{Connection, PgConnection};
use tokio::time::timeout;
use zirbana::app::process::Ready;
use zirbana::local::Local;
use zirbana::names::Name;
use zirbana::resource::connection::Property;
use zirbana_docker::ports::{Reservation, lasting, reserve};
use zirbana_docker::projects::plan::{Plan, Policy};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Owner, Project, Resource};
use zirbana_leases::pool::Shared;
use zirbana_placement::catalog::interface;
use zirbana_placement::services::{Instance, ShareKind, reverse_proxy};
use zirbana_postgres::PostgresError;
use zirbana_postgres::installation::POOLER;
use zirbana_state::records::Fingerprint;

use super::Isolation;
use crate::host::ownership::{Component, NAMESPACE};
use crate::host::paths::{EngineHome, path_digest};
use crate::host::processors;
use crate::services::containers::{ServiceHost, ServiceLifetime, specs};
use crate::services::traefik::Overwrites;
use crate::services::{ServiceTarget, issued, postgres};
use crate::state::checkouts::Records;
use crate::state::record::{Cluster, Engine, Location, Member, MemberRecord, Record};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const ANSWER: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

pub(in crate::development) struct Server {
    pub(super) record: Record,
    pub(super) container: String,
    containers: Vec<NEVec<ContainerSpec>>,
}

pub(in crate::development) struct Servers<'process> {
    pub(super) docker: &'process Docker,
    pub(super) home: EngineHome<'process>,
    pub(in crate::development) project: Project,
    owner: Owner,
    pub(super) bound: NonZero<usize>,
    ports: nonpoison::Mutex<BTreeMap<Name, BTreeSet<NonZero<u16>>>>,
}

impl<'process> Servers<'process> {
    pub(super) fn new(docker: &'process Docker, home: EngineHome<'process>, owner: Owner) -> Self {
        Self { docker, home, project: project(owner.clone()), owner, bound: processors(), ports: nonpoison::Mutex::default() }
    }

    pub(super) const fn target<'target>(&'target self, stored: MemberRecord<'target>) -> ServiceTarget<'target> {
        ServiceTarget { docker: self.docker, project: &self.project, stored, bound: self.bound }
    }

    pub(super) async fn open(&self, source: &Instance, isolation: Isolation) -> Result<Arc<Server>, DeploymentError> {
        let is_taken = |leaf: &DeploymentError| matches!(leaf, DeploymentError::Foreign(failure) if matches!(failure.downcast_ref(), Some(DockerError::PortAllocated { .. })));
        let opening = || Box::pin(self.opened(source, isolation));
        opening.retry(ConstantBuilder::default().with_delay(Duration::ZERO)).when(|failure| failure.leaves(None).all(|(_, leaf)| is_taken(leaf))).await
    }

    fn reserve(&self, source: &Instance, recorded: &BTreeSet<NonZero<u16>>) -> io::Result<BTreeMap<NonZero<u16>, Reservation>> {
        let mut held = self.ports.lock();
        let others = held.iter().filter(|(name, _)| *name != source.name()).flat_map(|(_, ports)| ports);
        let mut candidates = lasting(&others.chain(recorded).copied().collect());
        let reserving = source.hosting.ports().iter().map(|&port| Ok::<_, io::Error>((port, reserve(&mut candidates)?.ok_or(io::ErrorKind::AddrInUse)?)));
        let reserved = reserving.collect::<Result<BTreeMap<_, _>, _>>()?;
        held.insert(source.name().clone(), reserved.values().map(|reservation| reservation.port).collect());
        Ok(reserved)
    }

    async fn opened(&self, source: &Instance, isolation: Isolation) -> Result<Arc<Server>, DeploymentError> {
        let Self { docker, project, owner, .. } = self;
        let front = interface(source.category).is_proxied.then(|| Ok::<_, DeploymentError>(Instance { name: proxy(source.name())?, ..reverse_proxy(None, |engine| engine) })).transpose()?;
        let sources = iter::once(Instance { shares: Vec::new(), ..source.clone() }).chain(front).collect::<Vec<_>>();
        let mut record = issued(Record::default(), &sources)?;
        let installation = source.postgres_installation().map_err(postgres::invalid(source.name()))?;
        let reserved = self.reserve(source, &Records::read(self.home).await?.0.ports)?;
        record.instances.values_mut().for_each(|held| _ = held.members.entry(Location::Local).or_default());
        if let Some(held) = record.instances.get_mut(source.name()) {
            let ports = reserved.iter().map(|(&port, reservation)| (port, reservation.port)).collect();
            held.members.insert(Location::Local, Member { ports, ..Member::default() });
            held.startup.clone_from(&source.settings);
            if let Some((held, installation)) = held.ownership.as_deref_mut().zip(installation) {
                held.engine = Engine::Postgres(Some(Cluster { installation, system: None }));
            }
        }
        let lifetime = match isolation {
            Isolation::Shared => ServiceLifetime::Disposable { owner },
            Isolation::Own => ServiceLifetime::Restartable { owner },
        };
        let overwrites = if is_locked(source) { Overwrites::Refused } else { Overwrites::Allowed };
        let fronts = record.fronts(None, overwrites, |_| true);
        let services = record.instances.keys().map(|name| self.target(record.member(name, None)?).service(lifetime, &fronts)).collect::<Result<Vec<_>, DeploymentError>>()?;
        let containers = specs(project, ServiceHost { gateway: docker.daemon().await?.gateway, lifetime, .. }, services, &[])?;
        drop(reserved);
        let subject = project.container_name(source.name());
        let container = self.start(&containers).await?.remove(&Resource::Container(subject.clone())).ok_or(DockerError::Missing { subject })?;
        Ok(Arc::new(Server { record, container, containers }))
    }

    async fn start(&self, containers: &[NEVec<ContainerSpec>]) -> Result<BTreeMap<Resource, String>, DeploymentError> {
        let Self { docker, project, bound, .. } = self;
        let observed = Box::pin(docker.observe_project(project, *bound)).await?;
        let plan = Plan::new(&[], containers, &observed, &Policy { keeps_undeclared: true, .. })?;
        Ok(Box::pin(docker.apply_plan(plan, *bound)).await?)
    }

    pub(super) async fn withdraw(&self, server: &Server, record: &Record, instance: &Instance) -> Result<(), DeploymentError> {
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
        let names = server.containers.iter().flat_map(|set| set.iter()).map(|spec| spec.name.as_str());
        let observed = join_all(names.map(|name| self.docker.container(name))).await.into_iter().collect::<Result<Vec<_>, DockerError>>()?;
        let running = observed.iter().map(|held| held.as_ref().filter(|held| held.is_running()).map(|held| held.id.as_str())).collect::<Vec<_>>();
        match (running.contains(&Some(server.container.as_str())), running.contains(&None)) {
            (false, _) => Ok(None),
            (true, false) => Ok(Some(Arc::clone(server))),
            (true, true) => self.start(&server.containers).await.map(|_| Some(Arc::clone(server))),
        }
    }

    async fn close(&self, name: &Name) -> Result<(), DeploymentError> {
        let Self { docker, project, .. } = self;
        let (parts, unit) = ([name.clone(), proxy(name)?], project.container_name(name));
        let listed = docker.project_containers(project).await?;
        let own = listed.iter().filter(|held| matches!(Component::read(held.labels.as_ref()), Some(Component::Service { instance, .. }) if parts.contains(&instance)));
        let removed = join_all(own.filter_map(|held| held.id.as_deref()).map(|id| docker.remove(id))).await;
        DeploymentError::all(removed.into_iter().filter_map(Result::err).map(DeploymentError::from))?;
        self.ports.lock().remove(name);
        let network = docker.network(&unit).await?.and_then(|held| held.id);
        Ok(OptionFuture::from(network.as_deref().map(|id| docker.remove_network(&unit, id))).await.transpose().map(drop)?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn project(owner: Owner) -> Project {
    let name = format!("{}-{}-{}", owner.session, path_digest(Path::new(&owner.home)), owner.engine);
    Project::new(NAMESPACE, name).owned_by(owner)
}

pub(super) fn place(requested: impl IntoIterator<Item = Instance>, local: &Local, tenant: Option<&Name>) -> Result<Vec<Instance>, DeploymentError> {
    let placed = requested.into_iter().map(|instance| {
        let installation = instance.postgres_installation().map_err(postgres::invalid(instance.name()))?;
        let settings = installation.as_ref().map_or_else(|| instance.settings.clone(), |_| instance.startup(&local.postgres));
        let claim = Fingerprint::of(&(instance.category, instance.hosting, instance.hosting.image(), &installation, &settings, is_locked(&instance), tenant))?;
        let name = Name::derived(&zirbana_placement::catalog::instance(instance.category), &claim.to_string(), Some(POOLER))?;
        Ok(Instance { name, declared: None, settings, ..instance })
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
    let answering = asking.retry(pauses).notify(|failure, _| unanswered = Some(Report::new(failure).to_string()));
    let answered = timeout(Ready::within().into(), answering).await;
    let expired = |_| DeploymentError::reported(FailureClass::Unavailable, iter::chain([format!("the server gave no answer within {}", Ready::within())], unanswered).join(": "));
    answered.map_err(expired).flatten()
}

fn silent(server: &str) -> DeploymentError { DeploymentError::reported(FailureClass::Unavailable, format!("{server} did not answer a request within {ANSWER:?}")) }

fn unavailable(source: reqwest::Error) -> DeploymentError { DeploymentError::foreign(FailureClass::Unavailable, source.without_url()) }

fn is_locked(instance: &Instance) -> bool { instance.shares.iter().any(|share| matches!(&share.kind, ShareKind::Bucket(policy) if policy.lock)) }

pub(super) fn proxy(server: &Name) -> Result<Name, DeploymentError> { Ok(Name::try_new(format!("{server}-proxy"))?) }
