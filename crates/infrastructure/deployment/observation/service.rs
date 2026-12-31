use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use futures::stream::{self, TryStreamExt};
use serde::{Deserialize, Serialize};
use zirbana::daemon::HostDuty;
use zirbana::names::Name;
use zirbana::telemetry::ObservationStore;
use zirbana_docker::Project;
use zirbana_machine::Machine;
use zirbana_service_manager::supervision::Restart;
use zirbana_service_manager::{Service, ServiceManager, Trigger};

use super::collection::{self, Collecting};
use super::duties::HostDuties;
use super::monitoring::{self, Alerting};
use crate::DeploymentError;
use crate::host::duty::{Duty, Output};
use crate::host::paths::{EngineHome, Location};
use crate::host::{Run, ownership};
use crate::machines::daemons::{UnitName, settings_path};
use crate::state::record::Record;

// --- [TYPES] ---------------------------------------------------------------------------

#[expect(clippy::unsafe_derive_deserialize, reason = "The only unsafe code of its methods is what `tokio::join!` expands to")]
#[derive(Deserialize, Serialize)]
pub(crate) struct Settings {
    pub(super) backend: Name,
    pub(super) environment: Name,
    pub(super) host: Name,
    pub(super) database: PathBuf,
    pub(super) period: Duration,
    pub(super) stores: Vec<ObservationStore>,
    pub(super) collecting: Option<Collecting>,
    pub(super) alerting: Option<Alerting>,
}

impl Settings {
    pub(super) async fn read(path: &Path) -> Result<Self, DeploymentError> { Ok(zirbana::decoding::read(&fs_err::tokio::read(path).await?)?) }

    pub(super) fn project(&self) -> Project { ownership::project(&self.backend, &self.environment) }

    pub(crate) fn replace_credentials(self, instances: &BTreeSet<&Name>, record: &Record) -> Option<Self> {
        let collecting = self.collecting?.replace_credentials(instances, record)?;
        Some(Self { collecting: Some(collecting), ..self })
    }

    // --- [STORES]

    pub(super) fn is_store(&self, machine: &Name) -> bool { self.stores.iter().any(|store| store.on.name() == machine) }

    pub(super) fn ahead(&self) -> impl Iterator<Item = &ObservationStore> { self.stores.iter().take_while(|store| *store.on.name() != self.host) }

    pub(super) fn destination(&self, machine: &Name) -> String { format!("{}/{machine}", self.project().name) }

    pub(super) fn peers(&self) -> BTreeMap<String, (u32, &ObservationStore)> {
        let others = (0..).zip(&self.stores).filter(|(_, store)| *store.on.name() != self.host);
        others.map(|(position, store)| (self.destination(store.on.name()), (position, store))).collect()
    }
}

impl Duty for Settings {
    const NAME: &'static str = HostDuty::Monitor.into_str();

    async fn perform(self, run: &Run, _: &mut Output<'_>) -> Result<(), DeploymentError> {
        let collected = async { OptionFuture::from(self.collecting.as_ref().map(|collecting| self.collect(run, collecting))).await.unwrap_or(Ok(())) };
        let evaluated = async { OptionFuture::from(self.alerting.as_ref().map(|alerting| self.evaluate(run, alerting))).await.unwrap_or(Ok(())) };
        stream::select(stream::once(Box::pin(collected)), stream::once(Box::pin(evaluated))).try_collect().await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl HostDuties<'_> {
    pub(super) async fn planned_observer(&self, machine: &Machine, version: &str) -> Result<Service, DeploymentError> {
        let installed = machine.root().read(&settings_path(&self.operator.project, HostDuty::Monitor)).await?;
        let installed = installed.and_then(|contents| zirbana::decoding::read::<Settings>(&contents).ok());
        let planned = installed.map(|installed| Ok::<_, DeploymentError>(serde_json::to_vec(&Settings { alerting: Alerting::new(self)?, ..installed })?));
        Ok(self.observer_unit(version, planned.transpose()?.unwrap_or_default()))
    }

    pub(crate) async fn observer(&self, manager: &ServiceManager, version: &str, beside: &[Service], is_complete: bool) -> Result<Option<Service>, DeploymentError> {
        let Self { operator, machine, entrances, .. } = *self;
        if !monitoring::needed(operator.environment, machine, entrances) {
            return Ok(None);
        }
        let settings = settings_path(&operator.project, HostDuty::Monitor);
        let (collecting, alerting) = (Collecting::new(self, manager, beside, is_complete).await?, Alerting::new(self)?);
        OptionFuture::from(alerting.as_ref().map(|alerting| alerting.enroll(operator, &manager.machine, &settings))).await.transpose()?;
        let settings = Settings {
            backend: operator.document.backend.clone(),
            environment: operator.name().clone(),
            host: machine.name().clone(),
            database: settings.with_file_name("observations.sqlite3"),
            period: collection::period(operator.environment),
            stores: collection::stores(operator.environment).cloned().collect(),
            collecting,
            alerting,
        };
        Ok(Some(self.observer_unit(version, serde_json::to_vec(&settings)?)))
    }

    fn observer_unit(&self, version: &str, settings: Vec<u8>) -> Service {
        let unit = Settings::unit_holding(settings, UnitName::from(HostDuty::Monitor).place(&self.operator.project), &EngineHome::System.path(Location::Engine { version }));
        Service { trigger: Trigger::Continuous { restart: Restart::Always, .. }, ..unit }
    }
}
