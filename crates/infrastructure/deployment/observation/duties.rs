use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use oci_spec::image::Arch;
use secrecy::SecretString;
use tokio::sync::OnceCell;
use zirbana::daemon::HostDuty;
use zirbana::reference::{Id, Kind};
use zirbana_machine::Machine;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::Instance;
use zirbana_service_manager::{Service, ServiceManager};

use super::collection;
use super::metrics::Sources;
use super::monitoring::Monitor;
use super::monitoring::roles::Role;
use super::supervisor::Settings;
use crate::DeploymentError;
use crate::machines::daemons::{UnitName, settings_path};
use crate::operator::Operator;
use crate::services::postgres::queues::relays::Relay;
use crate::services::postgres::queues::{messaging, uses_messaging};
use crate::state::Snapshot;
use crate::state::work::duties::Assignment;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct HostDuties<'run> {
    pub operator: &'run Operator<'run>,
    pub placement: &'run Placement,
    pub state: &'run Snapshot,
    pub machine: &'run Id<{ Kind::Machine }>,
    pub entrances: &'run BTreeSet<Id<{ Kind::Machine }>>,
    pub hosted: Option<&'run [Instance]>,
}

impl HostDuties<'_> {
    pub(crate) fn is_needed(&self) -> bool {
        let Self { operator, placement, state, machine, entrances, hosted } = self;
        let relays = messaging(&state.services).any(|database| state.writes_on(&database.instance, Some(machine.name()))) || placement.relays.values().any(|on| on.contains(*machine));
        hosted.is_some_and(|instances| relays || instances.iter().any(|instance| uses_messaging(instance, &state.services)) || operator.has_archive_services(placement, instances, machine, state))
            || Settings::new(operator, placement, state, machine).is_some()
            || Role::new(operator.environment, entrances, machine).is_some()
    }

    pub(crate) fn assignments(&self, key: &SecretString) -> Result<Vec<Assignment>, DeploymentError> {
        let supervised = Settings::new(self.operator, self.placement, self.state, self.machine).map(|_| Assignment::Supervise(self.operator.project.name.clone()));
        let monitored = self.monitor()?.map(|monitor| monitor.recorded(key)).transpose()?.map(|settings| Assignment::Monitor(Box::new(settings)));
        Ok(supervised.into_iter().chain(monitored).collect())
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
        let supervisor = OptionFuture::from(Settings::new(operator, placement, state, machine).map(async |settings| settings.service(project, version().await?)));
        let (hosted, supervisor) = tokio::join!(hosted, supervisor);
        hosted.into_iter().flatten().chain([(HostDuty::Supervisor, supervisor.transpose())]).collect()
    }

    pub(crate) async fn planned_monitor(&self, machine: &Machine, architecture: &Arch) -> Result<Option<Service>, DeploymentError> {
        let Some(monitor) = self.monitor()? else { return Ok(None) };
        let installed = machine.root().read(&settings_path(&self.operator.project, HostDuty::Monitor)).await?;
        let sources = installed.and_then(|contents| zirbana::decoding::read::<Monitor>(&contents).ok()?.sources);
        let release = self.operator.host.engine.release(self.machine.name(), architecture).await?;
        UnitName::from(HostDuty::Monitor).continuous(&monitor.sampling(Some(sources.unwrap_or_default()))?, &self.operator.project, &release.version).map(Some)
    }

    pub(crate) async fn assigned_monitor(&self, manager: &ServiceManager, version: &str, beside: &[Service], is_complete: bool) -> Result<Option<Service>, DeploymentError> {
        let Some(monitor) = self.monitor()? else { return Ok(None) };
        let daemons = collection::daemons(&self.operator.project, manager, beside, is_complete).await?;
        let monitor = monitor.sampling(Some(Sources::placed(self, daemons)))?;
        monitor.enroll(self.operator, &manager.machine).await?;
        UnitName::from(HostDuty::Monitor).continuous(&monitor, &self.operator.project, version).map(Some)
    }

    fn monitor(&self) -> Result<Option<Monitor>, DeploymentError> {
        let database = settings_path(&self.operator.project, HostDuty::Monitor).with_file_name("observations.sqlite3");
        Monitor::new(self.operator, self.placement, self.entrances, self.machine, database)
    }
}
