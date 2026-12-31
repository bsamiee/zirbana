use core::iter;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Itertools;
use secrecy::SecretString;
use url::Host;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana::resource::Request;
use zirbana_docker::ProjectClient;
use zirbana_docker::containers::published_ports;
use zirbana_machine::Machine;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::postgres_image;
use zirbana_placement::connection::DatabaseEndpoint;
use zirbana_placement::services::{Hosting, Instance, ShareKind};
use zirbana_postgres::connection::Tls;
use zirbana_postgres::docker::{Container, MemberAddress, PoolerConfiguration, Router};
use zirbana_postgres::pgbouncer::{PoolerLimits, Routes, Timeline};
use zirbana_postgres::replication::{self, MemberName};
use zirbana_reachability::paths::Namespace;
use zirbana_service_manager::supervision::Scope;
use zirbana_ssh::Client;

use super::{Routing, SETTLING};
use crate::DeploymentError;
use crate::application::Platform;
use crate::containers::pinned;
use crate::errors::refused;
use crate::host::ownership::{Component, ServiceRole, router};
use crate::machines::bootstrap::{Destination, install};
use crate::machines::daemons::{UnitName, manager};
use crate::network::connectivity::Connectivity;
use crate::operator::Claimed;
use crate::services::Administration;
use crate::services::members::Members;
use crate::services::operations::assigned;
use crate::services::postgres::ServerRequest;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::state::Snapshot;
use crate::state::record::{ListeningPort, Location, Login, Pooler};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SITES]

pub(crate) struct Site {
    pub(crate) connection: Client,
    pub(crate) docker: ProjectClient,
    pub(crate) home: PathBuf,
    pub(crate) version: String,
}

impl Site {
    pub(crate) async fn reach(claimed: &Claimed<'_>, state: &Snapshot, on: &Id<{ Kind::Machine }>) -> Result<Self, DeploymentError> {
        let connection = claimed.client(claimed.require(on)?, state).await?;
        let docker = claimed.claim.fenced(claimed.engine(&connection)?);
        let host = Machine::from(connection.clone());
        let Destination { home, architecture } = Destination::read(&host, on.name()).await?;
        let release = claimed.host.engine.release(on.name(), &architecture).await?;
        install(&manager(host, &home), &release, &BTreeSet::from([Scope::System])).await?;
        Ok(Self { connection, docker, home, version: release.version })
    }
}

// --- [ENTRANCES]

pub(crate) struct Entrances<'run> {
    pub(crate) claimed: Claimed<'run>,
    pub(crate) connectivity: &'run Connectivity<'run>,
    pub(crate) instance: &'run Instance<Hosting>,
    pub(crate) limits: PoolerLimits,
    pub(crate) logins: BTreeMap<String, SecretString>,
}

impl Entrances<'_> {
    pub(crate) async fn open(&self, on: &Id<{ Kind::Machine }>, port: NonZero<u16>, site: &Site) -> Result<(), DeploymentError> {
        let Self { claimed, connectivity, instance, limits, logins } = self;
        let (state, name, project) = (connectivity.state, instance.name(), &claimed.project);
        let stored = state.services.stored(name)?;
        let replication = state.replication(name).ok_or_else(|| PlanError::unrecorded(name))?;
        let Login { user, password, .. } = stored.instance.credentials.router.as_ref().ok_or_else(|| stored.missing("login of its routers".to_owned()))?;
        let image = pinned(postgres_image(&stored.instance.cluster().ok_or_else(|| PlanError::unrecorded(name))?.installation));
        let members = Members::new(instance, connectivity);
        let (reached, [pooled, asked]) = Self::reached(&members, on)?;
        let writer = reached.get(&members.name(replication.writer.name())?).ok_or_else(|| refused(&instance.address(), format!("does not write on {} yet", replication.writer)))?;
        let databases = self.staleness();
        let fixed = Routes::fixed(databases.keys().cloned(), &writer.address.host, writer.address.port);
        let routes = Routes { timeline: Some(Timeline { system: replication.system, id: replication.timeline }), ..fixed };
        let labels = [Component::Service { instance: name.clone(), role: ServiceRole::Router }.label()].into();
        let configuration = PoolerConfiguration { image, labels, tls: pooled, logins: logins.clone(), limits: limits.clone(), routes, .. };
        self.end_former(site).await?;
        site.docker.ensure_network(project.network()).await?;
        Container { docker: &site.docker, name: &router(name), .. }.pooler(port, password).run(&configuration, SETTLING).await?;
        let (user, password) = (user.clone(), password.clone());
        let router = Router { system: replication.system, timeline: replication.timeline, members: reached, databases, user, password, tls: asked };
        Routing { project: project.clone(), instance: name.clone(), port, router }.install(site.connection.clone().into(), &site.home, &site.version).await?;
        self.record(on, true).await
    }

    pub(crate) async fn record(&self, on: &Id<{ Kind::Machine }>, is_ready: bool) -> Result<(), DeploymentError> {
        let recording = self.claimed.claim.update(|next| {
            let recorded = next.services.instances.get_mut(self.instance.name()).and_then(|held| held.poolers.get_mut(&Location::from(Some(on))));
            recorded.into_iter().for_each(|pooler| pooler.is_ready = is_ready);
            Ok::<_, DeploymentError>(())
        });
        recording.await
    }

    async fn end_former(&self, Site { connection, docker, .. }: &Site) -> Result<(), DeploymentError> {
        let (project, recorded) = (&self.claimed.project, &self.connectivity.state.services.instances);
        let listed = docker.summaries().await?;
        let former = listed.iter().filter_map(|held| match Component::read(held.labels.as_ref())? {
            Component::Service { instance, role: ServiceRole::Router } if !recorded.contains_key(&instance) => Some((instance, held.id.as_deref()?)),
            _ => None,
        });
        for (instance, container) in former {
            UnitName::Router(instance.to_string()).dismiss(connection.clone().into(), project).await?;
            docker.stop(container).await?;
            docker.remove_owned([container]).await?;
        }
        Ok(())
    }

    fn staleness(&self) -> BTreeMap<String, Option<Duration>> {
        let requests = self.claimed.document.apps.iter().flat_map(|app| app.resources.iter().map(move |(key, request)| (request.address(&app.id, key), request)));
        let stated = requests.filter_map(|(owner, request)| if let Request::Postgres(postgres) = request { Some((owner, Duration::from(postgres.max_staleness?))) } else { None });
        let stated = stated.collect::<BTreeMap<_, _>>();
        let databases = self.instance.shares.iter().filter(|share| matches!(share.kind, ShareKind::Database { .. }));
        let databases = databases.map(|share| (share.object().to_owned(), stated.get(&share.owner).copied())).into_grouping_map();
        databases.reduce(|strictest, _, other| strictest.zip(other).map(|(strictest, other)| strictest.min(other))).into_iter().collect()
    }

    fn reached(members: &Members<'_>, on: &Id<{ Kind::Machine }>) -> Result<(BTreeMap<MemberName, MemberAddress>, [Tls; 2]), DeploymentError> {
        let [pooled, asked] = [Namespace::Container, Namespace::Host].map(|namespace| members.endpoints(on, namespace, |_| true));
        let (pooled, asked) = (pooled?, asked?);
        let tls = [&pooled, &asked].map(|servers| match servers.first() {
            Some((_, DatabaseEndpoint { tls, .. })) => tls.authority().map_or_else(|| tls.clone(), |authority| Tls::Server(authority.to_owned())),
            None => Tls::Disabled,
        });
        let addressed = iter::zip(pooled, asked).map(|((member, pooled), (_, asked))| {
            let host = match asked.host {
                Host::Ipv4(host) => Some(IpAddr::V4(host)),
                Host::Ipv6(host) => Some(IpAddr::V6(host)),
                Host::Domain(_) => None,
            };
            let address = replication::Address { host: pooled.host, resolved: host.map(|host| SocketAddr::new(host, asked.port.get())), port: pooled.port };
            Ok::<_, DeploymentError>((members.name(member.name())?, MemberAddress { address, distance: u32::from(member != on) }))
        });
        Ok((addressed.collect::<Result<_, _>>()?, tls))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Claimed<'_> {
    pub(crate) async fn place_pooler(&self, instance: &Name, on: &Id<{ Kind::Machine }>, connection: &Client, published: &BTreeSet<NonZero<u16>>) -> Result<NonZero<u16>, DeploymentError> {
        let (state, location) = (self.state(), Location::from(Some(on)));
        if let Some(pooler) = state.services.stored(instance)?.instance.poolers.get(&location) {
            return Ok(pooler.port);
        }
        let slot = (instance.clone(), ListeningPort::Pooler);
        let drawn = assigned(connection, &state.services.ports(Some(on.name())), [slot], published, &BTreeSet::new()).await?;
        let port = drawn.into_values().next().ok_or_else(|| refused(&on.into(), "has no free port for a PgBouncer"))?;
        let recording = self.claim.update(|next| {
            next.services.instances.entry(instance.clone().into()).or_default().poolers.insert(location.clone(), Pooler { port, is_ready: false });
            Ok::<_, DeploymentError>(())
        });
        recording.await.map(|()| port)
    }

    pub(crate) async fn admit_program(&self, platform: &impl Platform, program: &Address, on: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let known = self.state();
        if !platform.connectivity(&known).routed_servers(program).any(|instance| lacks(&known, instance, on)) {
            return Ok(());
        }
        let state = (**self).state().await?;
        let connectivity = platform.connectivity(&state);
        for instance in connectivity.routed_servers(program).filter(|instance| lacks(&state, instance, on)) {
            let address = instance.address();
            let opening = async |claimed: &Claimed<'_>| claimed.open_pooler(platform, instance, on).await;
            let turn = self.shared.poolers.lock().await;
            Box::pin(self.briefly([&address], format_args!("start a PgBouncer for {address} on {on}"), opening)).await?;
            drop(turn);
        }
        let addresses = connectivity.routed_servers(program).map(Instance::address).collect::<Vec<_>>();
        for address in &addresses {
            self.claim.current_at(address).await?;
        }
        Ok(())
    }

    pub(crate) async fn open_pooler(&self, platform: &impl Platform, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        if !lacks(&*self.claim.with_current_writers().await?, instance, on) {
            return Ok(());
        }
        let (name, claim) = (instance.name(), self.claim);
        let site = Site::reach(self, &claim.state(), on).await?;
        let observed = site.docker.observe().await?;
        let port = self.place_pooler(name, on, &site.connection, &published_ports(&observed.containers)).await?;
        let state = claim.with_current_writers().await?;
        let connectivity = platform.connectivity(&state);
        let exchange = MessageExchange::read(self, &connectivity.placement.resources.instances, claim.into(), |_| true).await.placed(connectivity.placement);
        let dividing =
            async |server: Administration<'_>| Box::pin(self.context().divide_connections(&server, &ServerRequest::retaining(state.services.stored(name)?, &state, &exchange, &instance.shares))).await;
        let (limits, logins) = self.administer(claim.into(), name, dividing).await?;
        Entrances { claimed: *self, connectivity: &connectivity, instance, limits, logins }.open(on, port, &site).await
    }
}

fn lacks(state: &Snapshot, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> bool { state.services.instances.get(instance.name()).is_none_or(|record| !record.leads_from(on)) }
