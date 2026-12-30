use core::fmt;
use core::num::NonZero;
use std::error::Report;

use async_trait::async_trait;
use futures::{StreamExt, future::join, stream::BoxStream};
use jiff::Timestamp;
use zirbana_accounts::{Observation, ProviderError, quotas::Quota};
use zirbana_costs::prices::Estimate;

use crate::filesystems::{Files, MountTargetRequest, Redundancy, Request, Service, SharedFilesystem, Throughput};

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
    Filesystem(FilesystemOrder<'input>),
    MountTarget { subnet: Option<&'input str>, filesystem: Option<&'input Observation<SharedFilesystem>> },
    Snapshot(&'input Observation<SharedFilesystem>),
}

impl<'input> From<Request<'input>> for Order<'input> {
    fn from(request: Request<'input>) -> Self { Self::Filesystem(request.into()) }
}

impl<'input> From<MountTargetRequest<'input>> for Order<'input> {
    fn from(MountTargetRequest { filesystem, subnet, .. }: MountTargetRequest<'input>) -> Self { Self::MountTarget { subnet: Some(subnet), filesystem: Some(filesystem) } }
}

#[derive(Debug, Clone, Copy)]
pub struct FilesystemOrder<'input> {
    pub redundancy: Redundancy,
    pub tier: Option<&'input str> = None,
    pub capacity: Option<NonZero<u64>> = None,
    pub iops: Option<NonZero<u32>> = None,
    pub throughput: Option<Throughput> = None,
    pub automatic_backups: Option<bool> = None,
    pub current: Option<&'input Observation<SharedFilesystem>> = None,
}

impl FilesystemOrder<'_> {
    #[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
    fn resulting(self) -> Self {
        let Some(SharedFilesystem { tier, capacity, iops, throughput, automatic_backups, .. }) = self.current.map(|filesystem| &filesystem.observed) else { return self };
        Self {
            tier: self.tier.or(tier.as_deref()),
            capacity: self.capacity.or(*capacity),
            iops: self.iops.or(*iops),
            throughput: self.throughput.or(*throughput),
            automatic_backups: self.automatic_backups.or(*automatic_backups),
            ..self
        }
    }

    #[cfg(any(feature = "azure", feature = "google"))]
    fn sized(&self, capacity: Estimate) -> Estimate {
        match self.capacity {
            Some(bytes) => capacity.of_bytes(bytes),
            None => capacity.omit(["the order leaves out the capacity".to_owned()]),
        }
    }
}

impl<'input> From<Request<'input>> for FilesystemOrder<'input> {
    fn from(Request { redundancy, service }: Request<'input>) -> Self {
        match service {
            Service::AzureFiles { capacity, iops, throughput_mibps } => Self { redundancy, capacity: Some(capacity), iops, throughput: throughput_mibps.map(Throughput::Provisioned), .. },
            Service::Efs { throughput, automatic_backups } => Self { redundancy, throughput: Some(throughput), automatic_backups, .. },
            Service::Filestore { capacity, iops, tier, .. } => Self { redundancy, tier, capacity: Some(capacity), iops, .. },
        }
    }
}

#[cfg(any(feature = "aws", feature = "azure"))]
fn holder(filesystem: &Observation<SharedFilesystem>) -> String { format!("of {}", filesystem.identity.id.rsplit('/').next().unwrap_or_default()) }

// --- [OFFERS]

#[async_trait]
pub trait Offers: Files {
    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError>;

    fn quotas<'order>(&'order self, order: Order<'order>, at: Timestamp) -> BoxStream<'order, Result<Quota, ProviderError>>;

    async fn offer(&self, order: Order<'_>, at: Timestamp) -> Offer {
        let (estimate, quotas) = join(self.estimate(order, at), self.quotas(order, at).collect()).await;
        Offer { estimate: estimate.unwrap_or_else(|error| Estimate::unknown(&error)), quotas }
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
