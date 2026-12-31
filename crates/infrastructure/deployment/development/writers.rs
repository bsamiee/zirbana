use core::time::Duration;
use std::collections::BTreeSet;
use std::path::Path;

use bollard::models::ContainerSummary;
use futures::future::{join, join_all};
use itertools::Itertools;
use jiff::SignedDuration;
use sqlx::Transaction;
use tokio::time::Instant;
use zirbana::daemon::HostDuty;
use zirbana_docker::containers::pause::Paused;
use zirbana_docker::{Docker, Label, ProjectClient};
use zirbana_postgres::Server;
use zirbana_service_manager::{Control, ProcessState, ServiceError, ServiceId, ServiceManager};

use super::environment::Lease;
use super::sessions::SessionAction;
use crate::errors::both;
use crate::host::ownership::{Component, NAMESPACE};
use crate::host::paths::EngineHome;
use crate::machines::daemons::{UnitName, service_prefix};
use crate::operator::{Claimed, Context};
use crate::services::postgres::queues::hold_deliveries;
use crate::state::checkouts::{Checkout, Writers};
use crate::state::work::registration::Executable;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

pub(super) struct Pause<'claim> {
    claimed: Claimed<'claim, Context<'claim>>,
    lease: &'claim Lease,
    pub(super) writers: Writers,
    deliveries: Vec<Transaction<'static, sqlx::Postgres>>,
    since: Instant,
}

impl Pause<'_> {
    pub(super) async fn end(self) -> Result<SignedDuration, DeploymentError> {
        let Self { claimed, lease, deliveries, since, .. } = self;
        drop(join_all(deliveries.into_iter().map(Transaction::rollback)).await);
        lease.perform(SessionAction::Restore).await?;
        let waited = since.elapsed().as_millis().try_into().map_or(SignedDuration::MAX, SignedDuration::from_millis);
        claimed.record_pause(Writers::default()).await.map(|()| waited)
    }
}

// --- [SESSIONS]

pub(super) struct Halted {
    containers: Paused,
    daemons: BTreeSet<ServiceId>,
}

impl Halted {
    pub(super) async fn resume(self, home: &Path) -> Result<(), DeploymentError> {
        let (resumed, thawed) = join(self.containers.resume(), thaw(home, &self.daemons)).await;
        let moved = |ran: &BTreeSet<String>| format!("container {} ran on while its data was copied. Repeat the command", ran.iter().join(", "));
        let stood = resumed.map_err(DeploymentError::from).and_then(|ran| ran.is_empty().ok_or_else(|| DeploymentError::reported(FailureClass::Retry, moved(&ran))));
        DeploymentError::cleaned(stood, thawed)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'claim> Claimed<'claim, Context<'claim>> {
    pub(super) async fn pause(&self, lease: &'claim Lease, databases: &[(Server<'_>, &str)]) -> Result<Pause<'claim>, DeploymentError> {
        let writers = self.writers(&lease.docker).await?;
        self.record_pause(writers.clone()).await?;
        let since = Instant::now();
        if let Err(failure) = lease.perform(SessionAction::Halt(writers.clone())).await {
            return DeploymentError::cleaned(Err(failure), self.wake(&lease.docker).await);
        }
        let pause = Pause { claimed: *self, lease, writers, deliveries: Vec::new(), since };
        let holding = join_all(databases.iter().map(|(server, name)| hold_deliveries(server, name))).await;
        match holding.into_iter().collect::<Result<_, DeploymentError>>() {
            Ok(deliveries) => Ok(Pause { deliveries, ..pause }),
            Err(failure) => DeploymentError::cleaned(Err(failure), pause.end().await.map(drop)),
        }
    }
}

impl Claimed<'_, Context<'_>> {
    async fn writers(&self, docker: &Docker) -> Result<Writers, DeploymentError> {
        let containers = async {
            let (label, running) = (format!("{}={}", NAMESPACE.key(Label::Project), self.project), "running".to_owned());
            let listed = docker.containers([("label".to_owned(), vec![label]), ("status".to_owned(), vec![running])].into()).await?;
            let is_writer = |container: &ContainerSummary| matches!(Component::read(container.labels.as_ref()), Some(Component::Process { .. } | Component::Container(_)));
            Ok(listed.into_iter().filter(is_writer).filter_map(|container| container.id).collect())
        };
        let daemons = async {
            let (services, prefix) = (self.home().services(), service_prefix(&self.project));
            let scheduled = self.pending_workloads(|invocation| match &invocation.registration.executable {
                Executable::Daemon(daemon) => Some(ServiceId::new(invocation.name(), daemon.service.id.scope)),
                Executable::Container(_) => None,
            });
            let (known, scheduled) = join(services.services(&prefix), scheduled).await;
            let installed = known?.into_keys().filter(|id| UnitName::read(&self.project, &id.name) != Some(HostDuty::Workloads.into()));
            let reading = installed.chain(scheduled?).map(async |id| Ok::<_, DeploymentError>(is_running(&services, &id).await?.then_some(id)));
            join_all(reading).await.into_iter().filter_map(Result::transpose).collect()
        };
        let (containers, daemons) = join(containers, daemons).await;
        both(containers, daemons).map(|(containers, daemons)| Writers { containers, daemons })
    }

    async fn record_pause(&self, paused: Writers) -> Result<(), DeploymentError> {
        Ok(self.claim.update(|state| state.checkout = state.checkout.take().map(|checkout| Checkout { paused, ..checkout })).await?)
    }

    pub(super) async fn wake(&self, docker: &Docker) -> Result<(), DeploymentError> {
        let state = self.state();
        let Some(paused) = state.checkout.as_ref().map(|checkout| &checkout.paused).filter(|paused| !paused.is_empty()) else { return Ok(()) };
        let (woken, thawed) = join(docker.resume(&paused.containers), thaw(&self.host.home, &paused.daemons)).await;
        DeploymentError::cleaned(woken.map_err(DeploymentError::from), thawed)?;
        self.record_pause(Writers::default()).await
    }
}

impl Writers {
    pub(super) async fn halt(self, docker: &ProjectClient, home: &Path) -> Result<Halted, DeploymentError> {
        const LONGEST: Duration = Duration::from_hours(1);
        let services = EngineHome::User(home).services();
        let halted = Halted { containers: docker.pause(self.containers, Some(LONGEST)).await?, daemons: self.daemons };
        match DeploymentError::settled(halted.daemons.iter().map(async |id| Ok(services.control(id, Control::Freeze).await?))).await {
            Ok(()) => Ok(halted),
            Err(failure) => DeploymentError::cleaned(Err(failure), halted.resume(home).await),
        }
    }
}

async fn is_running(services: &ServiceManager, id: &ServiceId) -> Result<bool, ServiceError> {
    let status = services.status(id).await?;
    Ok(status.is_some_and(|status| matches!(status.process, ProcessState::Running { .. })))
}

async fn thaw(home: &Path, daemons: &BTreeSet<ServiceId>) -> Result<(), DeploymentError> {
    let services = EngineHome::User(home).services();
    let thawing = daemons.iter().map(async |id| if is_running(&services, id).await? { Ok(services.control(id, Control::Thaw).await?) } else { Ok(()) });
    DeploymentError::settled(thawing).await
}
