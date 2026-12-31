use core::iter;
use std::collections::BTreeMap;

use futures::future::OptionFuture;
use oci_spec::image::Arch;
use tokio::sync::OnceCell;
use zirbana::daemon::HostDuty;
use zirbana::reference::{Id, Kind};
use zirbana_machine::Machine;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::Instance;
use zirbana_service_manager::supervision::Restart;
use zirbana_service_manager::{Service, ServiceManager, Trigger};

use super::collection;
use super::metrics::Sources;
use super::monitoring::Monitor;
use super::monitoring::roles::Roles;
use crate::DeploymentError;
use crate::containers::volumes::shared;
use crate::host::duty::Duty;
use crate::host::paths::{EngineHome, Location};
use crate::machines::daemons::{UnitName, settings_path};
use crate::machines::supervisor::Settings;
use crate::operator::Operator;
use crate::services::postgres::queues::exchange::{messaging, uses_messaging};
use crate::services::postgres::queues::relays::Relay;
use crate::state::Snapshot;
use crate::state::work::continuity::Database;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct HostDuties<'run> {
    pub operator: &'run Operator<'run>,
    pub placement: &'run Placement,
    pub state: &'run Snapshot,
    pub machine: &'run Id<{ Kind::Machine }>,
    pub roles: Roles<'run>,
    pub hosted: Option<&'run [Instance]>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl HostDuties<'_> {
    pub(crate) fn is_needed(&self) -> bool {
        let Self { operator, placement, state, machine, roles, hosted } = self;
        let is_written_here = |database: Database| state.writes_on(&database.instance, Some(machine.name()));
        let relays = |instances: &[Instance]| {
            instances.iter().any(|instance| uses_messaging(instance, &state.services)) || messaging(&state.services).any(is_written_here) || placement.relays.values().any(|on| on.contains(*machine))
        };
        hosted.is_some_and(|instances| relays(instances) || operator.has_archive_services(placement, instances, machine, state))
            || Settings::new(operator, placement, machine).is_some()
            || roles.is_needed(machine)
    }

    pub(crate) async fn read(&self, relay: Result<Option<Relay>, DeploymentError>, architecture: &Arch) -> BTreeMap<HostDuty, Result<Option<Service>, DeploymentError>> {
        let Self { operator, placement, state, machine, hosted, .. } = *self;
        let (project, release) = (&operator.project, OnceCell::new());
        let version = async || {
            let release = release.get_or_try_init(async || operator.host.engine.release(machine.name(), architecture).await).await;
            release.map(|release| release.version.as_str())
        };
        let relay = async || OptionFuture::from(relay?.map(async |relay| relay.service(project, version().await?))).await.transpose();
        let hosted = OptionFuture::from(hosted.map(async |instances| {
            let (relay, archives) = tokio::join!(relay(), operator.archive_services(placement, instances, machine, state));
            iter::once((HostDuty::OutboxRelay, relay)).chain(archives)
        }));
        let settings = Settings::new(operator, placement, machine).map(|settings| Settings { volumes: shared::assigned(state, machine), ..settings });
        let supervisor = OptionFuture::from(settings.map(async |settings| settings.service(project, version().await?)));
        let (hosted, supervisor) = tokio::join!(hosted, supervisor);
        hosted.into_iter().flatten().chain([(HostDuty::Supervisor, supervisor.transpose())]).collect()
    }

    // --- [MONITOR]

    fn monitor(&self) -> Result<Option<Monitor>, DeploymentError> {
        let database = settings_path(&self.operator.project, HostDuty::Monitor).with_file_name("observations.sqlite3");
        Monitor::assigned(self.operator, self.placement, &self.roles, self.machine, database)
    }

    pub(crate) async fn planned_monitor(&self, machine: &Machine, architecture: &Arch) -> Result<Option<Service>, DeploymentError> {
        let Some(monitor) = self.monitor()? else { return Ok(None) };
        let installed = machine.root().read(&settings_path(&self.operator.project, HostDuty::Monitor)).await?;
        let sources = installed.and_then(|contents| Some(zirbana::decoding::read::<Monitor>(&contents).ok()?.collecting?.sources));
        let release = self.operator.host.engine.release(self.machine.name(), architecture).await?;
        self.monitor_unit(&release.version, &monitor.sampling(Some(sources.unwrap_or_default()))).map(Some)
    }

    pub(crate) async fn assigned_monitor(&self, manager: &ServiceManager, version: &str, beside: &[Service], is_complete: bool) -> Result<Option<Service>, DeploymentError> {
        let Some(monitor) = self.monitor()? else { return Ok(None) };
        let daemons = collection::daemons(&self.operator.project, manager, beside, is_complete).await?;
        monitor.enroll(self.operator, &manager.machine).await?;
        self.monitor_unit(version, &monitor.sampling(Some(Sources::placed(self, daemons)))).map(Some)
    }

    fn monitor_unit(&self, version: &str, monitor: &Monitor) -> Result<Service, DeploymentError> {
        let unit = monitor.unit(UnitName::from(HostDuty::Monitor).place(&self.operator.project), &EngineHome::System.path(Location::Engine { version }))?;
        Ok(Service { trigger: Trigger::Continuous { restart: Restart::Always, .. }, ..unit })
    }
}
