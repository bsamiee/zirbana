use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use oci_spec::image::Arch;
use tokio::sync::OnceCell;
use zirbana::daemon::HostDuty;
use zirbana::reference::{Id, Kind};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::Instance;
use zirbana_service_manager::{Service, ServiceManager};

use super::monitoring;
use crate::DeploymentError;
use crate::containers::volumes::shared;
use crate::machines::supervisor::Settings;
use crate::operator::Operator;
use crate::services::postgres::queues::exchange::uses_messaging;
use crate::services::postgres::queues::relays::Relay;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct HostDuties<'run> {
    pub operator: &'run Operator<'run>,
    pub placement: &'run Placement,
    pub state: &'run Snapshot,
    pub machine: &'run Id<{ Kind::Machine }>,
    pub entrances: &'run BTreeSet<Id<{ Kind::Machine }>>,
    pub instances: &'run [Instance],
    pub serves: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl HostDuties<'_> {
    pub(crate) fn is_needed(&self) -> bool {
        let Self { operator, placement, state, machine, entrances, instances, serves } = *self;
        let relays = || instances.iter().any(|instance| uses_messaging(instance, &state.services)) || placement.relays.values().any(|on| on.contains(machine));
        serves && (relays() || operator.has_archive_services(placement, instances, machine, state))
            || Settings::new(&operator.project, placement, machine).is_some()
            || monitoring::needed(operator.environment, machine, entrances)
    }

    pub(crate) async fn read(&self, relay: Result<Option<Relay>, DeploymentError>, manager: &ServiceManager, architecture: &Arch) -> BTreeMap<HostDuty, Result<Option<Service>, DeploymentError>> {
        let Self { operator, placement, state, machine, entrances, instances, serves } = *self;
        let (project, release) = (&operator.project, OnceCell::new());
        let version = async || {
            let release = release.get_or_try_init(async || operator.host.engine.release(machine.name(), architecture).await).await;
            release.map(|release| release.version.as_str())
        };

        // --- [SERVERS]

        let relay = async || OptionFuture::from(relay?.map(async |relay| relay.service(project, version().await?))).await.transpose();
        let hosted = OptionFuture::from(serves.then(async || {
            let (relay, archives) = tokio::join!(relay(), operator.archive_services(placement, instances, machine, state));
            iter::once((HostDuty::OutboxRelay, relay)).chain(archives)
        }));

        // --- [OBSERVERS]

        let settings = Settings::new(project, placement, machine).map(|settings| Settings { volumes: shared::assigned(state, machine), ..settings });
        let supervisor = OptionFuture::from(settings.map(async |settings| settings.service(project, version().await?)));
        let monitor = OptionFuture::from(monitoring::needed(operator.environment, machine, entrances).then(async || self.planned_observer(&manager.machine, version().await?).await));
        let (hosted, supervisor, monitor) = tokio::join!(hosted, supervisor, monitor);
        let observers = [(HostDuty::Supervisor, supervisor.transpose()), (HostDuty::Monitor, monitor.transpose())];
        hosted.into_iter().flatten().chain(observers).collect()
    }
}
