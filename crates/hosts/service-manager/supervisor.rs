use core::{future::pending, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use tokio::time::sleep;

use crate::errors::ServiceError;
use crate::service::Service;
use crate::status::{ProcessState, ServiceStatus};
use crate::supervision::{Field, ServiceReload, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Start,
    Restart,
    TryRestart,
    Resume,
    Stop,
    Enable,
    Disable,
    Freeze,
    Thaw,
    Signal(Signal),
}

#[async_trait]
pub(crate) trait Supervisor: Send + Sync {
    async fn services(&self, prefix: &str) -> Result<BTreeMap<String, ServiceStatus>, ServiceError>;

    async fn status(&self, name: &str) -> Result<ServiceStatus, ServiceError>;

    async fn processes(&self, name: &str) -> Result<BTreeSet<u32>, ServiceError> {
        Ok(match self.status(name).await?.process {
            ProcessState::Running { pid } => BTreeSet::from([pid.get()]),
            ProcessState::NotLoaded | ProcessState::Ended(_) => BTreeSet::new(),
        })
    }

    async fn ended(&self, _: &str) { pending().await }

    async fn wait_until_ended(&self, name: &str) -> Result<ServiceStatus, ServiceError> {
        loop {
            let status = self.status(name).await?;
            if !matches!(status.process, ProcessState::Running { .. }) {
                break Ok(status);
            }
            sleep(Duration::from_secs(1)).await;
        }
    }

    async fn open_file_limit(&self) -> Result<Option<u64>, ServiceError> { Ok(None) }

    async fn unsupported(&self, _: &Service) -> Result<Option<(Field, String)>, ServiceError> { Ok(None) }

    async fn reload_units(&self) -> Result<(), ServiceError> { Ok(()) }

    async fn reload(&self, name: &str, reload: &ServiceReload, within: Duration) -> Result<(), ServiceError>;

    async fn start(&self, name: &str) -> Result<(), ServiceError>;

    async fn restart(&self, name: &str) -> Result<(), ServiceError>;

    async fn stop(&self, name: &str) -> Result<ServiceStatus, ServiceError>;

    async fn retire(&self, name: &str) -> Result<(), ServiceError> { self.stop(name).await.map(drop) }

    async fn control(&self, name: &str, action: Control) -> Result<(), ServiceError>;
}
