use core::num::NonZero;
use core::time::Duration;
use std::error::Report;
use std::path::Path;

use futures::future::join_all;
use nonempty_collections::nev;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use url::Host;
use zirbana::daemon::ROUTER;
use zirbana::names::Name;
use zirbana::reference::Id;
use zirbana_docker::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Project, ProjectClient, SharedNetwork};
use zirbana_machine::Machine;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::postgres_image;
use zirbana_postgres::docker::{Container, PoolerConfiguration, Router, RouterReport};
use zirbana_postgres::installation::PORT;
use zirbana_postgres::pgbouncer::{Pooler, PoolerLimits, Routes};
use zirbana_postgres::{PostgresError, Server};
use zirbana_provisioning::outputs::Secret;

use super::containers::{ServiceHost, within};
use super::hosts::Services;
use super::postgres::recorded_databases;
use crate::DeploymentError;
use crate::containers::pinned;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::host::ownership::{ServiceRole, network_alias};
use crate::machines::daemons::{UnitName, manager};
use crate::operator::{Claimed, Context};
use crate::state::record::{InstanceRecord, Location};
use crate::state::{Claim, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod entrances;

// --- [VALUES] --------------------------------------------------------------------------

const SETTLING: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ROUTERS]

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Routing {
    project: Project,
    instance: Name,
    port: NonZero<u16>,
    console: Secret,
    router: Router,
}

impl Routing {
    async fn install(&self, machine: Machine, home: &Path, version: &str) -> Result<(), DeploymentError> {
        let unit = UnitName::Router(self.instance.to_string()).lasting(self, &self.project, version)?;
        Ok(manager(machine, home).install(&unit).await?)
    }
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

// --- [CONSOLES]

pub(super) struct Console {
    docker: ProjectClient,
    port: NonZero<u16>,
    password: SecretString,
}

impl Console {
    pub(super) fn pooler<'run>(&'run self, instance: &'run Name) -> Pooler<'run> { Container { docker: &self.docker, name: instance.as_ref(), .. }.pooler(self.port, &self.password) }
}

// --- [CONTAINERS]

pub(crate) struct Opening<'run> {
    pub(crate) docker: &'run ProjectClient,
    pub(crate) stored: InstanceRecord<'run>,
    pub(crate) port: NonZero<u16>,
    pub(crate) host: ServiceHost<'run>,
    pub(crate) peers: Vec<SharedNetwork> = Vec::new(),
}

impl Opening<'_> {
    pub(crate) async fn run(self, configuration: &PoolerConfiguration) -> Result<(SecretString, String), DeploymentError> {
        let Self { docker, stored, port, host, peers } = self;
        let cluster = stored.instance.cluster().ok_or_else(|| PlanError::unrecorded(stored.name))?;
        let container = Container { docker, name: stored.name.as_ref(), .. };
        let password = container.console_password().await?;
        let pooler = container.pooler(port, &password);
        let spec = pooler.spec(pinned(postgres_image(&cluster.installation)))?;
        let spec = host.container(docker, (stored.name, None), nev![docker.project.network().name], peers, spec)?;
        let id = pooler.run(configuration, spec, SETTLING).await?;
        Ok((password, id))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CHANGES]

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

// --- [CHECKOUTS]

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

impl<S> Claimed<'_, Services<'_, S>> {
    pub(super) async fn open_pooler(&self, name: &Name, server: &Server<'_>, limits: PoolerLimits) -> Result<(), DeploymentError> {
        let (state, project) = (self.state(), &self.docker.project);
        let (stored, unit) = (state.services.stored(name)?, ServiceRole::Server.container_name(project, name));
        let pooler = stored.instance.poolers.get(&Location::Local).ok_or_else(|| stored.missing("port of its PgBouncer"))?;
        let session = within(self.session, self.docker.container(&unit).await?.as_ref());
        let logins = server.login_secrets(&limits.users.keys().map(String::as_str).collect::<Vec<_>>()).await?;
        let routes = Routes::fixed(recorded_databases(stored.instance), &Host::Domain(network_alias(project, name)), PORT);
        let host = ServiceHost { gateway: self.daemon.gateway, session, .. };
        let configuration = PoolerConfiguration { logins, limits, routes, renews_sessions: !pooler.is_ready(), .. };
        let (_, id) = Opening { docker: self.docker, stored, port: pooler.port, host, .. }.run(&configuration).await?;
        self.claim.record_pooler(name, Location::Local, Some(id)).await
    }
}
