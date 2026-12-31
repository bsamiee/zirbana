use core::fmt;
#[cfg(any(feature = "azure", feature = "google"))]
use core::num::NonZero;
use std::error::Report;

use async_trait::async_trait;
use futures::future::join;
use jiff::Timestamp;
use zirbana_accounts::{Observation, ProviderError, quotas::Quota};
use zirbana_costs::prices::Estimate;

use crate::filesystems::{Files, Request, SharedFilesystem};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "google")]
mod google;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ORDERS]

#[derive(Debug, Clone, Copy)]
pub enum Order<'input> {
    Filesystem { request: Request<'input>, current: Option<&'input Observation<SharedFilesystem>> },
    MountTarget { subnet: Option<&'input str>, filesystem: Option<&'input Observation<SharedFilesystem>> },
    Snapshot(&'input Observation<SharedFilesystem>),
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
fn resulting<'input>(request: Request<'input>, current: Option<&'input Observation<SharedFilesystem>>) -> Request<'input> {
    let Some(SharedFilesystem { tier, capacity, iops, throughput, automatic_backups, .. }) = current.map(|filesystem| &filesystem.observed) else { return request };
    Request {
        tier: request.tier.or(tier.as_deref()),
        capacity: request.capacity.or(*capacity),
        iops: request.iops.or(*iops),
        throughput: request.throughput.or(*throughput),
        automatic_backups: request.automatic_backups.or(*automatic_backups),
        ..request
    }
}

#[cfg(any(feature = "azure", feature = "google"))]
fn sized(capacity: Option<NonZero<u64>>, rate: Estimate) -> Estimate {
    match capacity {
        Some(bytes) => rate.of_bytes(bytes),
        None => rate.omit(["the order leaves out the capacity".to_owned()]),
    }
}

#[cfg(any(feature = "aws", feature = "azure"))]
fn holder(filesystem: &Observation<SharedFilesystem>) -> String { format!("of {}", filesystem.identity.id.rsplit('/').next().unwrap_or_default()) }

// --- [OFFERS]

#[async_trait]
pub trait Offers: Files {
    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError>;

    async fn quotas(&self, order: Order<'_>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError>;

    async fn offer(&self, order: Order<'_>, at: Timestamp) -> Offer {
        let (estimate, quotas) = join(self.estimate(order, at), self.quotas(order, at)).await;
        Offer { estimate: estimate.unwrap_or_else(|error| Estimate::unknown(&error)), quotas: quotas.unwrap_or_else(|error| vec![Err(error)]) }
    }
}

#[derive(Debug)]
pub struct Offer {
    pub estimate: Estimate,
    pub quotas: Vec<Result<Quota, ProviderError>>,
}

impl Offer {
    pub fn exceeded(&self) -> impl Iterator<Item = &Quota> { self.quotas.iter().flatten().filter(|quota| quota.is_exceeded()) }
}

impl fmt::Display for Offer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.estimate)?;
        self.quotas.iter().try_for_each(|quota| match quota {
            Ok(quota) => write!(formatter, ", {quota}"),
            Err(error) => write!(formatter, ", unknown limit: {}", Report::new(error)),
        })
    }
}
