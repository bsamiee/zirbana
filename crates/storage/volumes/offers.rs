use async_trait::async_trait;
use jiff::Timestamp;
use zirbana_accounts::{Observation, ProviderError};
use zirbana_costs::quotes::Quote;

use crate::filesystems::{Files, Request, SharedFilesystem};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "google")]
mod google;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Offers: Files {
    async fn quote<'order>(&'order self, order: Order<'order>, at: Timestamp) -> Result<Quote<'order>, ProviderError>;
}

#[derive(Debug, Clone, Copy)]
pub enum Order<'input> {
    Filesystem { request: Request<'input>, current: Option<&'input Observation<SharedFilesystem>> },
    MountTarget { subnet: Option<&'input str>, filesystem: Option<&'input Observation<SharedFilesystem>> },
    Snapshot(&'input Observation<SharedFilesystem>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "azure"))]
fn holder(filesystem: &Observation<SharedFilesystem>) -> String { format!("of {}", filesystem.identity.id.rsplit('/').next().unwrap_or_default()) }
