use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::join_all;
use itertools::Itertools;
use nonempty_collections::nev;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use url::Host;
use zirbana::daemon::ROUTER;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::containers::published_ports;
use zirbana_docker::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Gateway, Project, ProjectClient};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::postgres_image;
use zirbana_placement::connection::DatabaseEndpoint;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_postgres::docker::{Container, MemberAddress, PoolerConfiguration, Router, RouterReport};
use zirbana_postgres::installation::PORT;
use zirbana_postgres::pgbouncer::{Pooler, PoolerLimits, Routes};
use zirbana_postgres::replication::{self, Timeline};
use zirbana_postgres::{PostgresError, Server};
use zirbana_provisioning::outputs::Secret;
use zirbana_reachability::paths::{Endpoint, Namespace, Transport, Trust};
use zirbana_service_manager::ServiceManager;
use zirbana_service_manager::supervision::Scope;
use zirbana_ssh::Client;

use super::hosts::{Services, assigned};
use super::members::Members;
use super::postgres::queues::MessageExchange;
use super::postgres::{ServerRequest, recorded_databases};
use super::{Administration, ServiceHost, server_tls, within};
use crate::application::Platform;
use crate::containers::pinned;
use crate::errors::refused;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::host::ownership::{ServiceRole, network_alias};
use crate::machines::bootstrap::{destination, install};
use crate::machines::daemons::UnitName;
use crate::operator::{Claimed, Context};
use crate::state::logins::PasswordLogin;
use crate::state::record::{InstanceRecord, ListeningPort, Location};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const SETTLING: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Routing {
    project: Project,
    instance: Name,
    port: NonZero<u16>,
    console: Secret,
    router: Router,
}

impl Duty for Routing {
    const NAME: &'static str = ROUTER;

    async fn perform(self, run: &Run, _: &mut Output<'_>) -> Result<(), DeploymentError> {
        let docker = Docker::connect(zirbana_docker::Host::socket(SYSTEM_SOCKET.as_ref()))?.project(&self.project, NonZero::<usize>::MIN);
        let pooler = Container { docker: &docker, name: self.instance.as_ref(), .. }.pooler(self.port, &self.console);
        let mut known = Vec::new();
        let report = |turn: Result<RouterReport<'_>, &PostgresError>| {
            let failures = match turn {
                Ok(RouterReport { silent, .. }) => silent.iter().map(|(member, error)| format!("{member}: {}", Report::new(error.as_ref()))).collect(),
                Err(error) => vec![Report::new(error).to_string()],
            };
            if known != failures {
                failures.iter().for_each(|failure| tracing::warn!(%failure, "could not ask a member or lead the connections"));
                known = failures;
            }
        };
        let routing = async || -> Result<(), DeploymentError> {
            let Err(ended) = self.router.run(&pooler, report).await;
            Err(ended.into())
        };
        run.serve(routing).await
    }
}

pub(super) struct Console {
    docker: ProjectClient,
    port: NonZero<u16>,
    password: SecretString,
}

impl Console {
    pub(super) fn pooler<'run>(&'run self, instance: &'run Name) -> Pooler<'run> { Container { docker: &self.docker, name: instance.as_ref(), .. }.pooler(self.port, &self.password) }
}

pub(crate) struct Site {
    pub(crate) connection: Client,
    pub(crate) docker: ProjectClient,
    pub(crate) gateway: Gateway,
    pub(crate) services: ServiceManager,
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
        Ok(Self { connection, docker, gateway, services, version: Some(release.version) })
    }
}

pub(crate) struct Entrances<'run> {
    claimed: Claimed<'run>,
    members: Members<'run>,
    limits: PoolerLimits,
    logins: BTreeMap<String, SecretString>,
}

impl<'run> Entrances<'run> {
    pub(crate) async fn new(claimed: Claimed<'run>, members: Members<'run>, server: &Server<'_>, limits: PoolerLimits) -> Result<Self, DeploymentError> {
        let logins = server.login_secrets(limits.users.keys()).await?;
        Ok(Self { claimed, members, limits, logins })
    }

    pub(crate) async fn open(&self, on: &Id<{ Kind::Machine }>, port: NonZero<u16>, site: &Site) -> Result<(), DeploymentError> {
        let Self { claimed, members, limits, logins } = self;
        let Members { instance, connectivity } = *members;
        let (state, name, project) = (connectivity.state, instance.name(), &claimed.project);
        let stored = state.services.stored(name)?;

        let [pooled, asked] = [Namespace::Container, Namespace::Host].map(|namespace| members.endpoints(on, namespace, None));
        let (pooled, asked) = (pooled?, asked?);
        let [pooled_tls, asked_tls] = [&pooled, &asked].map(|servers| match servers.first() {
            Some((_, DatabaseEndpoint { tls, .. })) => tls.authority().map_or_else(|| tls.clone(), |authority| Transport::Tls(Trust::Server(authority.to_owned()))),
            None => Transport::Plain,
        });
        let reached = iter::zip(pooled, asked).map(|((member, pooled), (_, asked))| {
            let asked = Endpoint { host: Some(asked.host), port: Some(asked.port), .. };
            let address = replication::Address { host: pooled.host, resolved: asked.address(), port: pooled.port };
            Ok::<_, DeploymentError>((members.name(member.name())?, MemberAddress { address, distance: u32::from(member != on) }))
        });
        let reached = reached.collect::<Result<BTreeMap<_, _>, _>>()?;

        let writer = state.writer_of(instance).ok_or_else(|| PlanError::unrecorded(name))?;
        let MemberAddress { address, .. } = reached.get(&members.name(writer.name())?).ok_or_else(|| refused(&instance.address(), format!("does not write on {writer} yet")))?;
        let timeline = state.replication(name).map(|replication| Timeline { system: replication.system, id: replication.timeline });
        let stated = instance.shares.iter().filter_map(|share| Some((share.object().to_owned(), share.kind.try_as_database_ref()?.max_staleness.map(Duration::from))));
        let strictest = stated.into_grouping_map().reduce(|strictest, _, other| strictest.zip(other).map(|(strictest, other)| strictest.min(other)));
        let databases = recorded_databases(stored.instance).map(|database| (database.to_owned(), None)).chain(strictest).collect::<BTreeMap<_, _>>();
        let routes = Routes { timeline, ..Routes::fixed(databases.keys().cloned(), &address.host, address.port) };

        let is_served = instance.hosting.runs_on(on.name());
        let addresses = is_served.then(|| connectivity.addresses(on)).into_iter().flatten().collect::<Vec<_>>();
        let client_tls = is_served.then(|| connectivity.server_tls(instance, on)).flatten().map(server_tls);
        let configuration = PoolerConfiguration { tls: pooled_tls, client_tls, logins: logins.clone(), limits: limits.clone(), routes, renews_sessions: !stored.instance.leads_from(on) };
        let host = ServiceHost { gateway: site.gateway, addresses: &addresses, peers: &connectivity.peers(instance, on), .. };
        let (console, id) = host.open_pooler(&site.docker, stored, port, &configuration).await?;

        match (timeline, state.is_replicated(instance)) {
            (Some(timeline), true) => {
                let (PasswordLogin { user, password }, version) = (&stored.member_logins()?.router, site.version.as_deref());
                let router = Router { timeline, members: reached, databases, user: user.clone(), password: SecretString::clone(password), tls: asked_tls };
                let routing = Routing { project: project.clone(), instance: name.clone(), port, console: console.into(), router };
                let version = version.ok_or_else(|| refused(&on.into(), "has no engine that could lead its PgBouncer"))?;
                site.services.install(&UnitName::Router(name.to_string()).continuous(&routing, project, version)?).await?;
            }
            (Some(_), false) => {
                UnitName::Router(name.to_string()).dismiss(site.services.machine.clone(), project).await?;
                Container { docker: &site.docker, name: name.as_ref(), .. }.pooler(port, &console).route(&configuration.routes, SETTLING).await?;
            }
            (None, true) => return Err(PlanError::unrecorded(name).into()),
            (None, false) => (),
        }
        claimed.claim.record_pooler(name, Location::from(Some(on)), Some(id)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceHost<'_> {
    pub(crate) async fn open_pooler(&self, docker: &ProjectClient, stored: InstanceRecord<'_>, port: NonZero<u16>, settings: &PoolerConfiguration) -> Result<(SecretString, String), DeploymentError> {
        let cluster = stored.instance.cluster.as_ref().ok_or_else(|| PlanError::unrecorded(stored.name))?;
        let container = Container { docker, name: stored.name.as_ref(), .. };
        let password = container.console_password().await?;
        let pooler = container.pooler(port, &password);
        let spec = pooler.spec(pinned(postgres_image(&cluster.installation)));
        let id = pooler.run(settings, self.container(docker, (stored.name, None), nev![docker.project.network().name], spec)?, SETTLING).await?;
        Ok((password, id))
    }
}

impl Claim {
    pub(crate) async fn record_pooler(&self, instance: &Name, location: Location, container: Option<String>) -> Result<(), DeploymentError> {
        let recording = self.update(|next| {
            if let Some(pooler) = next.services.instances.get_mut(instance).and_then(|held| held.poolers.get_mut(&location)) {
                pooler.container = container;
            }
        });
        Ok(recording.await?)
    }
}

impl Context<'_> {
    pub(super) async fn consoles<'record>(&self, state: &Snapshot, stored: InstanceRecord<'record>) -> Vec<(&'record Location, Result<Option<Console>, DeploymentError>)> {
        let is_up = |location: &Location| location.machine().is_none_or(|on| !state.target(on.name()).is_down());
        let ready = stored.instance.poolers.iter().filter(|(location, pooler)| pooler.is_ready() && is_up(location));
        let reading = ready.map(async |(location, _)| {
            let console = async {
                let docker = self.docker(location.machine().map(Id::name), state).await?;
                let console = Container { docker: &docker, name: stored.name.as_ref(), .. }.console().await?;
                Ok::<_, DeploymentError>(console.map(|(port, password)| Console { docker, port, password }))
            };
            (location, console.await)
        });
        join_all(reading).await
    }
}

impl<S> Claimed<'_, Services<'_, S>> {
    pub(super) async fn open_pooler(&self, name: &Name, server: &Server<'_>, limits: PoolerLimits) -> Result<(), DeploymentError> {
        let (state, project) = (self.state(), &self.docker.project);
        let (stored, unit) = (state.services.stored(name)?, ServiceRole::Server.container_name(project, name));
        let pooler = stored.instance.poolers.get(&Location::Local).ok_or_else(|| stored.missing("port of its PgBouncer"))?;
        let session = within(self.session, self.docker.container(&unit).await?.as_ref());
        let logins = server.login_secrets(limits.users.keys()).await?;
        let routes = Routes::fixed(recorded_databases(stored.instance), &Host::Domain(network_alias(project, name)), PORT);
        let host = ServiceHost { gateway: self.daemon.gateway, session, .. };
        let configuration = PoolerConfiguration { logins, limits, routes, renews_sessions: !pooler.is_ready(), .. };
        let (_, id) = host.open_pooler(self.docker, stored, pooler.port, &configuration).await?;
        self.claim.record_pooler(name, Location::Local, Some(id)).await
    }
}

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
        let open = async |server: &Administration<'_>, limits| Entrances::new(*self, Members::new(instance, &connectivity), server, limits).await?.open(on, port, &site).await;
        Box::pin(self.context().settle_databases(&request, open)).await.map(drop)
    }
}

fn lacks(state: &Snapshot, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> bool { state.services.instances.get(instance.name()).is_none_or(|record| !record.leads_from(on)) }
