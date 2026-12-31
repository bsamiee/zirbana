use core::num::NonZero;
use core::time::Duration;
use std::error::Report;
use std::path::Path;

use futures::future::join_all;
use serde::{Deserialize, Serialize};
use zirbana::daemon::ROUTER;
use zirbana::names::Name;
use zirbana_docker::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Host, Project, ProjectClient};
use zirbana_machine::Machine;
use zirbana_postgres::docker::{Container, Router, RouterReport};
use zirbana_postgres::pgbouncer::{Pooler, PoolerLimits, PoolerSample};
use zirbana_postgres::roles::PoolerChanges;
use zirbana_postgres::{PostgresError, Server};

use crate::DeploymentError;
use crate::errors::refused;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::host::ownership::{ServiceRole, router};
use crate::host::paths::{EngineHome, Location};
use crate::machines::daemons::{UnitName, lasting, manager};
use crate::operator::Context;
use crate::state::Snapshot;
use crate::state::record::InstanceRecord;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod entrances;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SETTLING: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Routing {
    pub(crate) project: Project,
    pub(crate) instance: Name,
    pub(crate) port: NonZero<u16>,
    pub(crate) router: Router,
}

impl Routing {
    pub(crate) async fn read(machine: &Machine, project: &Project, instance: &Name) -> Result<Option<Self>, DeploymentError> { UnitName::Router(instance.to_string()).settings(machine, project).await }

    pub(crate) async fn sample(&self, docker: &ProjectClient) -> Result<PoolerSample, DeploymentError> { Ok(self.pooler(docker, &router(&self.instance)).sample().await?) }

    const fn pooler<'run>(&'run self, docker: &'run ProjectClient, name: &'run str) -> Pooler<'run> { Container { docker, name, .. }.pooler(self.port, &self.router.password) }

    pub(crate) async fn install(&self, machine: Machine, home: &Path, version: &str) -> Result<(), DeploymentError> {
        let unit = self.unit(UnitName::Router(self.instance.to_string()).place(&self.project), &EngineHome::System.path(Location::Engine { version }))?;
        Ok(manager(machine, home).install(&lasting(unit)).await?)
    }
}

impl Duty for Routing {
    const NAME: &'static str = ROUTER;

    async fn perform(self, run: &Run, _: &mut Output<'_>) -> Result<(), DeploymentError> {
        let (docker, name) = (Docker::connect(Host::socket(SYSTEM_SOCKET.as_ref()))?.project(&self.project, NonZero::<usize>::MIN), router(&self.instance));
        let pooler = self.pooler(&docker, &name);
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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CHANGES]

fn ready<'record>(state: &Snapshot, stored: InstanceRecord<'record>) -> impl Iterator<Item = (&'record Name, NonZero<u16>)> {
    let ready = stored.instance.poolers.iter().filter(|(_, pooler)| pooler.is_ready);
    ready.filter_map(|(location, pooler)| Some((location.machine()?.name(), pooler.port))).filter(move |(on, _)| !state.is_down(on))
}

impl Context<'_> {
    async fn running_router(&self, state: &Snapshot, on: &Name, unit: &str) -> Result<Option<ProjectClient>, DeploymentError> {
        let docker = self.docker(Some(on), state).await?;
        Ok(docker.container(unit).await?.is_some_and(|held| held.is_running()).then_some(docker))
    }

    pub(crate) async fn divide_routers<T>(
        &self,
        state: &Snapshot,
        stored: InstanceRecord<'_>,
        limits: &PoolerLimits,
        changing: impl Future<Output = Result<T, DeploymentError>>,
    ) -> Result<T, DeploymentError> {
        let (name, unit) = (router(stored.name), ServiceRole::Router.container_name(&self.project, stored.name));
        let Some(login) = &stored.instance.credentials.router else { return changing.await };
        let opening = ready(state, stored).map(async |(on, port)| {
            let running = self.running_router(state, on, &unit).await.unwrap_or_else(|error| {
                tracing::warn!(%on, instance = %stored.name, error = %Report::new(error), "leaves the limits of its PgBouncer to the next apply");
                None
            });
            Some((running?, port))
        });
        let opened = join_all(opening).await.into_iter().flatten().collect::<Vec<_>>();
        let poolers = opened.iter().map(|(docker, port)| (Container { docker, name: &name, .. }.pooler(*port, &login.password), limits.clone())).collect::<Vec<_>>();
        Pooler::divide(&poolers, SETTLING, changing).await
    }

    pub(crate) async fn follow_routers(&self, state: &Snapshot, stored: InstanceRecord<'_>, server: &Server<'_>, changes: PoolerChanges) -> Result<(), DeploymentError> {
        let has_routers = stored.instance.poolers.values().any(|pooler| pooler.is_ready);
        let Some(login) = stored.instance.credentials.router.as_ref().filter(|_| has_routers) else { return Ok(server.follow(changes).await?) };
        let (name, unit) = (router(stored.name), ServiceRole::Router.container_name(&self.project, stored.name));
        let admits = changes.logins.values().any(|login| login.secret().is_some());
        let opening = ready(state, stored).map(async |(on, port)| {
            let running = self.running_router(state, on, &unit).await?;
            let unlearned = || refused(&state.services.address(stored.name), format!("its PgBouncer on {on} does not run, so apps there could not use their next logins. Start it, and repeat this"));
            (running.is_some() || !admits).ok_or_else(unlearned)?;
            Ok::<_, DeploymentError>(running.map(|docker| (docker, port)))
        });
        let opened = join_all(opening).await.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
        let poolers = opened.iter().map(|(docker, port)| Container { docker, name: &name, .. }.pooler(*port, &login.password)).collect::<Vec<_>>();
        Pooler::follow_all(&poolers, server, changes, SETTLING).await?;
        Ok(())
    }
}
