use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use oci_spec::image::Arch;
use tokio::sync::OnceCell;
use zirbana::daemon::HostDuty;
use zirbana::environment::Environment;
use zirbana::reference::{Id, Kind};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::Instance;
use zirbana_service_manager::{Service, ServiceManager};

use super::monitoring;
use crate::DeploymentError;
use crate::containers::volumes::shared;
use crate::continuity::{archiving, schedule};
use crate::machines::supervisor::Settings;
use crate::operator::Operator;
use crate::services::postgres::queues::relays::Relay;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct HostDuties<'run> {
    pub operator: &'run Operator<'run>,
    pub environment: &'run Environment,
    pub placement: &'run Placement,
    pub state: &'run Snapshot,
    pub machine: &'run Id<{ Kind::Machine }>,
    pub entrances: &'run BTreeSet<Id<{ Kind::Machine }>>,
    pub instances: &'run [Instance],
    pub serves: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl HostDuties<'_> {
    pub(crate) async fn read(&self, relay: Result<Option<Relay>, DeploymentError>, manager: &ServiceManager, architecture: &Arch) -> BTreeMap<HostDuty, Result<Option<Service>, DeploymentError>> {
        let Self { operator, environment, placement, state, machine, entrances, instances, serves } = *self;
        let (project, release) = (&operator.project, OnceCell::new());
        let version = async || {
            let release = release.get_or_try_init(async || operator.host.engine.release(machine.name(), architecture).await).await;
            release.map(|release| release.version.as_str())
        };

        // --- [SERVERS]

        let relay = async || OptionFuture::from(relay?.map(async |relay| relay.service(project, version().await?))).await.transpose();
        let hosted = OptionFuture::from(serves.then(async || {
            let is_written = |instance: &&Instance| placement.resources.instances.iter().any(|placed| placed.name() == instance.name() && state.is_written_on(placed, machine));
            let written = instances.iter().filter(is_written);
            let archive = schedule::service(operator, environment, written.clone(), schedule::volumes(placement, machine), state);
            let copying = archiving::service(operator, environment, instances, machine, state);
            let prune = schedule::deletion_service(operator, environment, placement, machine, state);
            let (relay, sanitized) = tokio::join!(relay(), schedule::sanitized_service(operator, environment, written, state));
            [(HostDuty::OutboxRelay, relay), (HostDuty::Backup, archive), (HostDuty::BackupSanitized, sanitized), (HostDuty::BackupPrune, prune), (HostDuty::BaseBackup, copying)]
        }));

        // --- [OBSERVERS]

        let settings = Settings::new(project, placement, machine).map(|settings| Settings { volumes: shared::assigned(state, machine), ..settings });
        let supervisor = OptionFuture::from(settings.map(async |settings| settings.service(project, version().await?)));
        let monitor = OptionFuture::from(monitoring::needed(environment, machine, entrances).then(async || self.planned_observer(&manager.machine, version().await?).await));
        let (hosted, supervisor, monitor) = tokio::join!(hosted, supervisor, monitor);
        let observers = [(HostDuty::Supervisor, supervisor.transpose()), (HostDuty::Monitor, monitor.transpose())];
        hosted.into_iter().flatten().chain(observers).collect()
    }
}
