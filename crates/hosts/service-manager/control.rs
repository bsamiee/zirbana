use std::collections::BTreeSet;

use zirbana_machine::Privilege;

use crate::bus::Bus;
use crate::errors::ServiceError;
use crate::launchd::Domain;
use crate::manager::ServiceManager;
use crate::service::ServiceId;
use crate::status::ServiceStatus;
use crate::supervision::{Manager, Scope};
use crate::supervisor::{Control, Supervisor};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub(crate) async fn connect(&self, scope: Scope, privilege: Privilege, login: Option<&str>) -> Result<Option<Box<dyn Supervisor + '_>>, ServiceError> {
        match self.manager {
            Manager::Launchd => Ok(Some(Box::new(Domain::connect(self, scope).await?))),
            Manager::Systemd => Bus::connect(&self.machine, scope, privilege, &self.unit_folder(scope), login).await.map(|connection| connection.map::<Box<dyn Supervisor>, _>(|bus| Box::new(bus))),
        }
    }

    pub(crate) async fn supervisor(&self, scope: Scope, privilege: Privilege) -> Result<Box<dyn Supervisor + '_>, ServiceError> {
        self.connect(scope, privilege, None).await?.ok_or_else(|| self.offline(scope))
    }

    pub async fn control(&self, id: &ServiceId, action: Control) -> Result<(), ServiceError> { self.control_with(id, action, async || Ok(())).await }

    pub async fn control_with<E: From<ServiceError>>(&self, ServiceId { name, scope }: &ServiceId, action: Control, before: impl AsyncFnOnce() -> Result<(), E>) -> Result<(), E> {
        let supervisor = self.supervisor(*scope, (*scope).into()).await?;
        before().await?;
        Ok(supervisor.control(name, action).await?)
    }

    pub async fn stop(&self, ServiceId { name, scope }: &ServiceId) -> Result<ServiceStatus, ServiceError> { self.supervisor(*scope, (*scope).into()).await?.stop(name).await }

    pub async fn processes(&self, ServiceId { name, scope }: &ServiceId) -> Result<BTreeSet<u32>, ServiceError> { self.supervisor(*scope, Privilege::User).await?.processes(name).await }

    pub async fn wait_until_ended(&self, ServiceId { name, scope }: &ServiceId) -> Result<ServiceStatus, ServiceError> { self.supervisor(*scope, Privilege::User).await?.wait_until_ended(name).await }
}
