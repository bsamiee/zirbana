use core::time::Duration;
use std::collections::BTreeSet;
use std::path::Path;

use bollard::models::ContainerSummary;
use futures::future::{join, join_all};
use itertools::Itertools;
use zirbana::daemon::HostDuty;
use zirbana::literal;
use zirbana::reference::LOCAL;
use zirbana_docker::containers::pause::Paused;
use zirbana_docker::{Docker, Label, Project};
use zirbana_machine::Machine;
use zirbana_service_manager::{Control, ProcessState, ServiceError, ServiceId, ServiceManager};

use crate::application::workloads::running_daemons;
use crate::errors::both;
use crate::host::ownership::{Component, NAMESPACE};
use crate::host::paths::EngineHome;
use crate::machines::daemons::{manager, service_prefix};
use crate::state::checkouts::{Checkout, Writers};
use crate::state::{Claim, ClaimStore};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Halted {
    containers: Paused,
    daemons: BTreeSet<ServiceId>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Writers {
    pub(super) async fn running(docker: &Docker, project: &Project, home: &Path) -> Result<Self, DeploymentError> {
        let services = manager(Machine::LOCAL, home);
        let (containers, daemons) = join(containers(docker, project), daemons(&services, home, project)).await;
        both(containers, daemons).map(|(containers, daemons)| Self { containers, daemons })
    }

    pub(super) async fn halt(self, docker: &Docker, home: &Path) -> Result<Halted, DeploymentError> {
        const LONGEST_HALT: Duration = Duration::from_hours(1);
        let services = manager(Machine::LOCAL, home);
        let halted = Halted { containers: docker.pause(&NAMESPACE, self.containers, Some(LONGEST_HALT)).await?, daemons: self.daemons };
        let frozen = join_all(halted.daemons.iter().map(|id| services.control(id, Control::Freeze))).await;
        match DeploymentError::all(frozen.into_iter().filter_map(Result::err).map(DeploymentError::from)) {
            Ok(()) => Ok(halted),
            Err(failure) => DeploymentError::cleaned(Err(failure), halted.resume(home).await),
        }
    }

    pub(super) async fn resume(&self, docker: &Docker, home: &Path) -> Result<(), DeploymentError> {
        let services = manager(Machine::LOCAL, home);
        let (woken, thawed) = join(docker.resume(&self.containers), thaw(&services, &self.daemons)).await;
        DeploymentError::cleaned(woken.map_err(DeploymentError::from), thawed)
    }
}

impl Halted {
    pub(super) async fn resume(self, home: &Path) -> Result<(), DeploymentError> {
        let services = manager(Machine::LOCAL, home);
        let (resumed, thawed) = join(self.containers.resume(), thaw(&services, &self.daemons)).await;
        let moved = |ran: &BTreeSet<String>| format!("container {} ran on while its data was copied. Repeat the command", ran.iter().join(", "));
        let stood = resumed.map_err(DeploymentError::from).and_then(|ran| ran.is_empty().ok_or_else(|| DeploymentError::reported(FailureClass::Retry, moved(&ran))));
        DeploymentError::cleaned(stood, thawed)
    }
}

pub(super) async fn record(claim: &Claim, paused: Writers) -> Result<(), DeploymentError> {
    let recording = claim.update(|state| {
        state.checkout = state.checkout.take().map(|checkout| Checkout { paused, ..checkout });
        Ok(())
    });
    recording.await
}

pub(super) async fn wake(docker: &Docker, home: &Path, claim: &Claim) -> Result<(), DeploymentError> {
    match &claim.state().checkout {
        Some(Checkout { paused, .. }) if !paused.is_empty() => {
            paused.resume(docker, home).await?;
            record(claim, Writers::default()).await
        }
        Some(_) | None => Ok(()),
    }
}

async fn containers(docker: &Docker, project: &Project) -> Result<BTreeSet<String>, DeploymentError> {
    let (label, running) = (format!("{}={project}", NAMESPACE.key(Label::Project)), "running".to_owned());
    let listed = docker.containers([("label".to_owned(), vec![label]), ("status".to_owned(), vec![running])].into()).await?;
    let is_writer = |held: &ContainerSummary| matches!(Component::read(held.labels.as_ref()), Some(Component::Process { .. } | Component::Container(_)));
    Ok(listed.into_iter().filter(is_writer).filter_map(|held| held.id).collect())
}

async fn daemons(services: &ServiceManager, home: &Path, project: &Project) -> Result<BTreeSet<ServiceId>, DeploymentError> {
    let (prefix, local, store) = (service_prefix(project), literal!(Name, LOCAL), ClaimStore::checkout(EngineHome::User(home), &project.name));
    let (observed, scheduled) = join(services.observe(&prefix, &[]), running_daemons(&store, &local)).await;
    let installed = observed?.services.into_keys().filter(|id| id.name.strip_prefix(&prefix) != Some(HostDuty::Workloads.into_str()));
    let reading = installed.chain(scheduled?).map(async |id| Ok::<_, DeploymentError>(is_running(services, &id).await?.then_some(id)));
    join_all(reading).await.into_iter().filter_map(Result::transpose).collect()
}

async fn is_running(services: &ServiceManager, id: &ServiceId) -> Result<bool, ServiceError> {
    let status = services.status(id).await?;
    Ok(status.is_some_and(|status| matches!(status.process, ProcessState::Running { .. })))
}

async fn thaw(services: &ServiceManager, daemons: &BTreeSet<ServiceId>) -> Result<(), DeploymentError> {
    let thawing = daemons.iter().map(async |id| if is_running(services, id).await? { services.control(id, Control::Thaw).await } else { Ok(()) });
    DeploymentError::all(join_all(thawing).await.into_iter().filter_map(Result::err).map(DeploymentError::from))
}
