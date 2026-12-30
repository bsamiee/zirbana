use core::num::NonZero;
use core::time::Duration;
use std::error::Report;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use serde::{Deserialize, Serialize};
use zirbana::daemon::ROUTER;
use zirbana::names::Name;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Host, Project};
use zirbana_machine::Machine;
use zirbana_postgres::docker::{Pooler, Router, RouterReport};
use zirbana_postgres::pgbouncer::{PoolerLimits, PoolerSample};
use zirbana_postgres::roles::{PooledLogin, PoolerChanges};
use zirbana_postgres::{PostgresError, Server};
use zirbana_service_manager::ServiceId;
use zirbana_service_manager::supervision::Scope;

use crate::DeploymentError;
use crate::errors::refused;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::host::ownership::{ServiceRole, router};
use crate::host::paths::{EngineHome, Location};
use crate::machines::daemons::{end_unit, keep_unit, lasting, service_prefix, settings_path};
use crate::operator::Operator;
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
    pub(crate) async fn read(machine: &Machine, project: &Project, instance: &Name) -> Result<Option<Self>, DeploymentError> {
        let (_, settings) = place(project, instance);
        let installed = machine.root().read(&settings).await?;
        Ok(installed.map(|installed| zirbana::decoding::read(&installed)).transpose()?)
    }

    pub(crate) async fn sample(&self, docker: &Docker) -> Result<PoolerSample, DeploymentError> { Ok(self.pooler(docker, &router(&self.instance)).sample().await?) }

    const fn pooler<'run>(&'run self, docker: &'run Docker, name: &'run str) -> Pooler<'run> { Pooler { docker, project: &self.project, name, port: self.port, password: &self.router.password } }

    pub(crate) async fn install(&self, machine: Machine, home: &Path, version: &str) -> Result<(), DeploymentError> {
        let unit = self.unit(place(&self.project, &self.instance), &EngineHome::System.path(Location::Engine { version }))?;
        keep_unit(lasting(unit), machine, home).await
    }
}

impl Duty for Routing {
    const NAME: &'static str = ROUTER;

    async fn perform(self, run: &Run, _: &mut Output<'_>) -> Result<(), DeploymentError> {
        let (docker, name) = (Docker::connect(Host::socket(SYSTEM_SOCKET.as_ref()))?, router(&self.instance));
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

// --- [UNITS]

fn place(project: &Project, instance: &Name) -> (ServiceId, PathBuf) {
    let unit = format!("{instance}.{ROUTER}");
    (ServiceId::new(format!("{}{unit}", service_prefix(project)), Scope::System), settings_path(project, &unit))
}

pub(crate) async fn dismiss(machine: Machine, project: &Project, instance: &Name) -> Result<(), DeploymentError> { end_unit(&place(project, instance).0, machine).await }

// --- [CHANGES]

fn ready<'record>(state: &Snapshot, stored: InstanceRecord<'record>) -> impl Iterator<Item = (&'record Name, NonZero<u16>)> {
    let ready = stored.instance.poolers.iter().filter(|(_, pooler)| pooler.is_ready);
    ready.filter_map(|(location, pooler)| Some((location.machine()?.name(), pooler.port))).filter(move |(on, _)| !state.is_down(on))
}

pub(crate) async fn divide<T>(
    operator: &Operator<'_>,
    (state, stored): (&Snapshot, InstanceRecord<'_>),
    limits: &PoolerLimits,
    changing: impl Future<Output = Result<T, DeploymentError>>,
) -> Result<T, DeploymentError> {
    let (name, unit) = (router(stored.name), ServiceRole::Router.container_name(&operator.project, stored.name));
    let login = stored.instance.credentials.router.as_ref();
    let opening = ready(state, stored).filter_map(|placed| Some((placed, &login?.password))).map(async |((on, port), password)| {
        let opened = async {
            let docker = operator.docker(Some(on), state).await?;
            let is_running = docker.container(&unit).await?.is_some_and(|held| held.is_running());
            Ok::<_, DeploymentError>(is_running.then_some((docker, port, password)))
        };
        opened.await.unwrap_or_else(|error| {
            tracing::warn!(%on, instance = %stored.name, error = %Report::new(error), "leaves the limits of its PgBouncer to the next apply");
            None
        })
    });
    let opened = join_all(opening).await.into_iter().flatten().collect::<Vec<_>>();
    let poolers = opened.iter().map(|(docker, port, password)| (Pooler { docker, project: &operator.project, name: &name, port: *port, password }, limits.clone())).collect::<Vec<_>>();
    Pooler::divide(&poolers, SETTLING, changing).await
}

pub(crate) async fn follow(operator: &Operator<'_>, (state, stored): (&Snapshot, InstanceRecord<'_>), server: &Server<'_>, changes: PoolerChanges) -> Result<(), DeploymentError> {
    let has_routers = stored.instance.poolers.values().any(|pooler| pooler.is_ready);
    let Some(login) = stored.instance.credentials.router.as_ref().filter(|_| has_routers) else { return Ok(server.follow(changes).await?) };
    let (name, unit) = (router(stored.name), ServiceRole::Router.container_name(&operator.project, stored.name));
    let admits = changes.logins.values().any(|login| match login {
        PooledLogin::Admitted { .. } | PooledLogin::Reset { .. } | PooledLogin::Disconnected { replacement: Some(_) } => true,
        PooledLogin::Disconnected { replacement: None } | PooledLogin::Removed => false,
    });
    let opening = ready(state, stored).map(async |(on, port)| {
        let docker = operator.docker(Some(on), state).await?;
        let is_running = docker.container(&unit).await?.is_some_and(|held| held.is_running());
        let unlearned = || refused(&state.services.address(stored.name), format!("its PgBouncer on {on} does not run, so apps there could not use their next logins. Start it, and repeat this"));
        (is_running || !admits).ok_or_else(unlearned)?;
        Ok::<_, DeploymentError>(is_running.then_some((docker, port)))
    });
    let opened = join_all(opening).await.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
    let poolers = opened.iter().map(|(docker, port)| Pooler { docker, project: &operator.project, name: &name, port: *port, password: &login.password }).collect::<Vec<_>>();
    Pooler::follow_all(&poolers, server, changes, SETTLING).await?;
    Ok(())
}
