use core::{future::pending, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::time::sleep;

use crate::errors::ServiceError;
use crate::status::ServiceStatus;
use crate::supervision::{ServiceReload, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub enum Ending {
    Stop,
    Retire,
}

#[async_trait]
pub(crate) trait Supervisor: Send + Sync {
    async fn services(&self, prefix: &str) -> Result<BTreeMap<String, ServiceStatus>, ServiceError>;

    async fn observe(&self, name: &str) -> Result<ServiceStatus, ServiceError>;

    async fn processes(&self, name: &str) -> Result<BTreeSet<u32>, ServiceError> { Ok(self.observe(name).await?.process.pid().map(NonZero::get).into_iter().collect()) }

    async fn ended(&self, _: &str) { pending().await }

    async fn wait_until_ended(&self, name: &str) -> Result<ServiceStatus, ServiceError> {
        loop {
            let status = self.observe(name).await?;
            if status.process.pid().is_none() {
                break Ok(status);
            }
            sleep(Duration::from_secs(1)).await;
        }
    }

    async fn open_file_limit(&self) -> Result<Option<u64>, ServiceError> { Ok(None) }

    async fn release(&self) -> Result<Option<u32>, ServiceError> { Ok(None) }

    async fn reload_units(&self) -> Result<(), ServiceError> { Ok(()) }

    async fn reload(&self, name: &str, reload: &ServiceReload, within: Duration) -> Result<(), ServiceError>;

    async fn relaunch(&self, name: &str) -> Result<(), ServiceError>;

    async fn end(&self, name: &str, ending: Ending) -> Result<ServiceStatus, ServiceError>;

    async fn control(&self, name: &str, action: Control) -> Result<(), ServiceError>;
}
