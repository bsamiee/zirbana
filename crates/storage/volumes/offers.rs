use async_trait::async_trait;
#[cfg(any(feature = "aws", feature = "azure"))]
use futures::future::{OptionFuture, join};
#[cfg(any(feature = "aws", feature = "azure"))]
use itertools::Itertools;
use jiff::Timestamp;
#[cfg(any(feature = "aws", feature = "azure"))]
use zirbana_accounts::quotas::{Quota, ServiceLimits};
use zirbana_accounts::{Observation, ProviderError};
#[cfg(any(feature = "aws", feature = "azure"))]
use zirbana_costs::Partial;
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

#[cfg(any(feature = "aws", feature = "azure"))]
async fn filesystem_limits(
    current: Option<&Observation<SharedFilesystem>>,
    limits: impl Future<Output = Result<ServiceLimits, ProviderError>>,
    (name, usage): (&str, impl Future<Output = Result<u64, ProviderError>>),
    ceilings: impl IntoIterator<Item = (&'static str, Option<u32>)>,
) -> Result<Partial<Quota>, ProviderError> {
    let (limits, usage) = join(limits, OptionFuture::from(current.is_none().then_some(usage))).await;
    let limits = limits?;
    let count = usage.map(|used| limits.count(name, None, Some(used?), Some(1)));
    let owner = current.map(holder);
    let own = ceilings.into_iter().filter_map(|(name, required)| Some(limits.count(name, owner.as_deref(), Some(0), Some(required?.into()))));
    Ok(count.into_iter().chain(own.filter_ok(Quota::is_exceeded)).collect())
}
