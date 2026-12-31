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
use zirbana_docker::containers::published_ports;
use zirbana_docker::{Gateway, ProjectClient};
use zirbana_machine::Machine;
use zirbana_placement::PlanError;
use zirbana_placement::connection::DatabaseEndpoint;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_postgres::Server;
use zirbana_postgres::connection::Tls;
use zirbana_postgres::docker::{Container, MemberAddress, PoolerConfiguration, Router};
use zirbana_postgres::pgbouncer::{PoolerLimits, Routes};
use zirbana_postgres::replication::{self, MemberName, Timeline};
use zirbana_reachability::paths::Namespace;
use zirbana_service_manager::supervision::Scope;
use zirbana_ssh::Client;

use super::{Opening, Routing, SETTLING};
use crate::application::Platform;
use crate::errors::refused;
use crate::machines::bootstrap::{destination, install};
use crate::machines::daemons::UnitName;
use crate::network::connectivity::Connectivity;
use crate::operator::Claimed;
use crate::services::containers::ServiceHost;
use crate::services::members::Members;
use crate::services::operations::assigned;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::postgres::{ServerRequest, recorded_databases};
use crate::services::{Administration, server_tls};
use crate::state::Snapshot;
use crate::state::logins::PasswordLogin;
use crate::state::record::{ListeningPort, Location};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SITES]

pub(crate) struct Site {
    pub(crate) connection: Client,
    pub(crate) docker: ProjectClient,
    pub(crate) gateway: Gateway,
    pub(crate) home: PathBuf,
    pub(crate) version: Option<String>,
}

impl Site {
    pub(crate) async fn reach(claimed: &Claimed<'_>, state: &Snapshot, on: &Id<{ Kind::Machine }>) -> Result<Self, DeploymentError> {
        let connection = claimed.client(claimed.require(on)?, state).await?;
        let docker = claimed.claim.fenced(claimed.engine(&connection)?);
        let (services, architecture) = destination(connection.clone().into(), on.name()).await?;
        let release = claimed.host.engine.release(on.name(), &architecture).await?;
        install(&services, &release, &BTreeSet::from([Scope::System])).await?;
        let gateway = docker.daemon().await?.gateway;
        Ok(Self { connection, docker, gateway, home: services.home, version: Some(release.version) })
    }
}

// --- [ENTRANCES]

pub(crate) struct Entrances<'run> {
    claimed: Claimed<'run>,
    connectivity: &'run Connectivity<'run>,
    instance: &'run Instance<Hosting>,
    limits: PoolerLimits,
    logins: BTreeMap<String, SecretString>,
}

impl<'run> Entrances<'run> {
    pub(crate) async fn new(
        claimed: Claimed<'run>,
        connectivity: &'run Connectivity<'run>,
        instance: &'run Instance<Hosting>,
        server: &Server<'_>,
        limits: PoolerLimits,
    ) -> Result<Self, DeploymentError> {
        let logins = server.login_secrets(&limits.users.keys().map(String::as_str).collect::<Vec<_>>()).await?;
        Ok(Self { claimed, connectivity, instance, limits, logins })
    }

    pub(crate) async fn open(&self, on: &Id<{ Kind::Machine }>, port: NonZero<u16>, site: &Site) -> Result<(), DeploymentError> {
        let Self { claimed, connectivity, instance, limits, logins } = self;
        let (state, name, project) = (connectivity.state, instance.name(), &claimed.project);
        let (stored, members) = (state.services.stored(name)?, Members::new(instance, connectivity));

        // --- [ROUTES]

        let (reached, [pooled, asked]) = Self::reached(&members, on)?;
        let writer = state.writer_of(instance).ok_or_else(|| PlanError::unrecorded(name))?;
        let MemberAddress { address, .. } = reached.get(&members.name(writer.name())?).ok_or_else(|| refused(&instance.address(), format!("does not write on {writer} yet")))?;
        let timeline = state.replication(name).map(|replication| Timeline { system: replication.system, id: replication.timeline });
        let stated = instance.shares.iter().filter_map(|share| Some((share.object().to_owned(), share.kind.try_as_database_ref()?.max_staleness.map(Duration::from))));
        let strictest = stated.into_grouping_map().reduce(|strictest, _, other| strictest.zip(other).map(|(strictest, other)| strictest.min(other)));
        let databases = recorded_databases(stored.instance).map(|database| (database.to_owned(), None)).chain(strictest).collect::<BTreeMap<_, _>>();
        let routes = Routes { timeline, ..Routes::fixed(databases.keys().cloned(), &address.host, address.port) };

        // --- [CONTAINER]

        let is_served = instance.hosting.runs_on(on.name());
        let addresses = is_served.then(|| connectivity.addresses(on)).into_iter().flatten().collect::<Vec<_>>();
        let client_tls = is_served.then(|| connectivity.server_tls(&instance.address(), on)).flatten().map(server_tls);
        let configuration = PoolerConfiguration { tls: pooled, client_tls, logins: logins.clone(), limits: limits.clone(), routes, renews_sessions: !stored.instance.leads_from(on) };
        let host = ServiceHost { gateway: site.gateway, addresses: &addresses, .. };
        let (console, id) = Opening { docker: &site.docker, stored, port, host, peers: connectivity.peers(instance, on) }.run(&configuration).await?;

        // --- [ROUTER]

        let machine = Machine::from(site.connection.clone());
        match (timeline, state.is_replicated(instance)) {
            (Some(timeline), true) => {
                let (PasswordLogin { user, password }, version) = (&stored.member_logins()?.router, site.version.as_deref());
                let router = Router { timeline, members: reached, databases, user: user.clone(), password: SecretString::clone(password), tls: asked };
                let routing = Routing { project: project.clone(), instance: name.clone(), port, console: console.into(), router };
                routing.install(machine, &site.home, version.ok_or_else(|| refused(&on.into(), "has no engine that could lead its PgBouncer"))?).await?;
            }
            (Some(_), false) => {
                UnitName::Router(name.to_string()).dismiss(machine, project).await?;
                Container { docker: &site.docker, name: name.as_ref(), .. }.pooler(port, &console).route(&configuration.routes, SETTLING).await?;
            }
            (None, true) => return Err(PlanError::unrecorded(name).into()),
            (None, false) => (),
        }
        claimed.claim.record_pooler(name, Location::from(Some(on)), Some(id)).await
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
        let state = self.state();
        if let Some(pooler) = state.services.stored(instance)?.instance.poolers.get(&Location::from(Some(on))) {
            return Ok(pooler.port);
        }
        let slot = (instance.clone(), ListeningPort::Pooler);
        let drawn = assigned(connection, &state.services.ports(Some(on.name())), [slot], published, &BTreeSet::new()).await?;
        let port = drawn.values().next().copied().ok_or_else(|| refused(&on.into(), "has no free port for a PgBouncer"))?;
        self.claim.update(|next| next.services.record_ports(Some(on), drawn)).await?;
        Ok(port)
    }

    pub(crate) async fn admit_program(&self, platform: &impl Platform, program: &Address, on: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let known = self.state();
        if !platform.connectivity(&known).pooled_servers(program).any(|instance| lacks(&known, instance, on)) {
            return Ok(());
        }
        let state = (**self).state().await?;
        let connectivity = platform.connectivity(&state);
        for instance in connectivity.pooled_servers(program).filter(|instance| lacks(&state, instance, on)) {
            let address = instance.address();
            if platform.holds(&address) && !self.claim.writes(&address) {
                let reason = format!("its PgBouncer on {on} does not lead yet, and only the run that starts this program may open it. The next `apply` does");
                return Err(DeploymentError::reported(FailureClass::Unavailable, reason).at(address));
            }
            let opening = async |claimed: &Claimed<'_>| claimed.open_pooler(platform, instance, on).await;
            let turn = self.shared.poolers.lock().await;
            Box::pin(self.briefly([&address], opening)).await?;
            drop(turn);
        }
        let servers = connectivity.pooled_servers(program).map(Instance::address).collect();
        Ok(self.claim.current_at(&servers).await.map(drop)?)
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
        let request = ServerRequest::retaining(state.services.stored(name)?, &state, &exchange, &instance.shares);
        let open = async |server: &Administration<'_>, limits| Entrances::new(*self, &connectivity, instance, server, limits).await?.open(on, port, &site).await;
        Box::pin(self.context().settle_databases(&request, None, open)).await?.complete().map(drop)
    }
}

fn lacks(state: &Snapshot, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> bool { state.services.instances.get(instance.name()).is_none_or(|record| !record.leads_from(on)) }
