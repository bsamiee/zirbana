use core::{future::ready, iter};
use std::sync::Arc;

use async_trait::async_trait;
use aws_sdk_efs::Client;
use aws_sdk_servicequotas::types::ServiceQuota;
use futures::future::{join, join3};
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::prelude::ToPrimitive;
use zirbana_accounts::aws::{Account, read_error};
use zirbana_accounts::quotas::{Quota, QuotaScope};
use zirbana_accounts::{Observation, ProviderError, Scope};
use zirbana_costs::prices::{Estimate, Price, PriceList, Query};

use super::{FilesystemOrder, Offers, Order, holder};
use crate::filesystems::aws::{PROVIDER, filesystems, mount_targets, without_snapshots};
use crate::filesystems::{Redundancy, SharedFilesystem, Throughput};

// --- [VALUES] --------------------------------------------------------------------------

const CONCURRENT_READS: usize = 8;

// --- [TYPES] ---------------------------------------------------------------------------

struct Limits {
    scope: QuotaScope,
    quotas: Arc<[ServiceQuota]>,
    observed: Timestamp,
}

impl Limits {
    async fn read(account: &Account, observed: Timestamp) -> Result<Self, ProviderError> {
        let (owner, quotas) = join(account.account_id(), account.service_quotas("elasticfilesystem")).await;
        Ok(Self { scope: QuotaScope { provider: PROVIDER, account: owner?, region: Some(account.region()?.to_owned()) }, quotas: quotas?, observed })
    }

    fn quota(&self, name: &str, holder: Option<&str>, used: usize, required: u64) -> Result<Quota, ProviderError> {
        let limit = self.quotas.iter().find(|quota| quota.quota_name() == Some(name)).and_then(|quota| quota.value()?.to_u64());
        self.scope.quota(&iter::once(name).chain(holder).join(" "), Some(used as u64), limit, Some(required), self.observed)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Offers for Account {
    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        match order {
            Order::Filesystem(order) => filesystem(self, order.resulting(), at).await,
            Order::MountTarget { .. } => traffic(self, at).await.map(|traffic| [Estimate::free("a mount target"), traffic].into_iter().sum()),
            Order::Snapshot(filesystem) => Err(without_snapshots(filesystem)),
        }
    }

    fn quotas<'order>(&'order self, order: Order<'order>, at: Timestamp) -> BoxStream<'order, Result<Quota, ProviderError>> {
        let read = async move {
            let quotas = match order {
                Order::Filesystem(order) => filesystem_quotas(self, order, at).await?,
                Order::MountTarget { subnet: Some(subnet), filesystem } => mount_target_quotas(self, subnet, filesystem, at).await?,
                Order::MountTarget { subnet: None, .. } | Order::Snapshot(_) => Vec::new(),
            };
            Ok::<_, ProviderError>(stream::iter(quotas))
        };
        read.try_flatten_stream().boxed()
    }
}

// --- [PRICES]

async fn filesystem(account: &Account, order: FilesystemOrder<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
    let (products, backups) = join(account.products(Query { service: "AmazonEFS", region: Some(account.region()?), .. }, at), backups(account, order, at)).await;
    let products = products?;
    let of = |subject: &str, attributes: &[(&str, &str)]| Estimate::of(subject, products.iter().filter(|product| attributes.iter().all(|(name, value)| product.has(name, value))));
    let class = match order.redundancy {
        Redundancy::Regional => "General Purpose",
        Redundancy::Zonal => "One Zone-General Purpose",
    };
    let throughput = match order.throughput {
        Some(Throughput::Bursting) => Estimate::default(),
        Some(Throughput::Elastic) => ["Read", "Write"].map(|access| of("elastic throughput", &[("storageClass", "EFS Storage"), ("accessType", access)])).into_iter().sum(),
        Some(Throughput::Provisioned(rate)) => of("provisioned throughput", &[("throughputClass", "Provisioned")]).times(rate.get().into()),
        None => Estimate { omissions: vec!["the order names no throughput mode, and EFS charges for each in its own way".to_owned()], .. },
    };
    Ok([of("stored files", &[("storageClass", class)]), throughput, backups.unwrap_or_else(|error| Estimate::unknown(&error))].into_iter().sum())
}

async fn backups(account: &Account, order: FilesystemOrder<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
    let subject = match (order.automatic_backups, order.redundancy) {
        (Some(false), _) | (None, Redundancy::Regional) => return Ok(Estimate::default()),
        (Some(true), _) => "automatic backups",
        (None, Redundancy::Zonal) => "automatic backups, which AWS makes of a filesystem in one zone unless `automaticBackups` is false",
    };
    let terms = [("backup_service", "EFS"), ("operation", "Storage"), ("storagetype", "Warm"), ("vaulttype", "BackupVault")];
    let products = account.products(Query { service: "AWSBackup", region: Some(account.region()?), terms: &terms }, at).await?;
    let estimate = Estimate::of(subject, products.iter());
    Ok(Estimate { prices: estimate.prices.into_iter().map(|price| Price { product: format!("{subject}: {}", price.product), ..price }).collect(), ..estimate })
}

async fn traffic(account: &Account, at: Timestamp) -> Result<Estimate, ProviderError> {
    let region = account.region()?;
    let terms = [("transferType", "IntraRegion"), ("fromRegionCode", region), ("toRegionCode", region)];
    let products = account.products(Query { service: "AWSDataTransfer", terms: &terms, .. }, at).await;
    Ok(Estimate::new("traffic with machines of another zone", &products, |_| true))
}

// --- [LIMITS]

async fn filesystem_quotas(account: &Account, order: FilesystemOrder<'_>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let count = async {
        match order.current {
            None => filesystems(Client::new(account.config()).describe_file_systems()).try_fold(0, |count, _| ready(Ok(count + 1))).await.map(Some),
            Some(_) => Ok(None),
        }
    };
    let (limits, count) = join(Limits::read(account, at), count).await;
    let (limits, count) = (limits?, count?);
    let provisioned = order.throughput.and_then(Throughput::provisioned).map(|rate| limits.quota("Provisioned throughput", order.current.map(holder).as_deref(), 0, rate.get().into()));
    Ok(count.map(|count| limits.quota("File systems per account", None, count, 1)).into_iter().chain(provisioned.into_iter().filter_ok(Quota::is_exceeded)).collect())
}

async fn mount_target_quotas(account: &Account, subnet: &str, filesystem: Option<&Observation<SharedFilesystem>>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let client = Client::new(account.config());
    let subnets = aws_sdk_ec2::Client::new(account.config()).describe_subnets().subnet_ids(subnet).send();
    let targets = filesystems(client.describe_file_systems())
        .map_ok(|native| mount_targets(client.describe_mount_targets().file_system_id(native.file_system_id)))
        .try_flatten_unordered(CONCURRENT_READS)
        .try_collect::<Vec<_>>();
    let (limits, subnets, targets) = join3(Limits::read(account, at), subnets.map_err(read_error("read the subnet of the mount target")), targets).await;
    let (limits, targets) = (limits?, targets?);
    let place = subnets?.subnets.into_iter().flatten().next().and_then(|subnet| subnet.vpc_id.zip(subnet.availability_zone_id));
    let (network, zone) = place.ok_or_else(|| ProviderError::incomplete(PROVIDER, subnet))?;
    let in_network = targets.iter().filter(|target| target.vpc_id.as_ref() == Some(&network)).count();
    let in_same_zone = filesystem.map(|filesystem| {
        let in_zone = targets.iter().filter(|target| target.file_system_id == filesystem.identity.id && target.availability_zone_id.as_ref() == Some(&zone));
        limits.quota("Mount targets per Availability Zone", Some(&format!("{zone} {}", holder(filesystem))), in_zone.count(), 1)
    });
    Ok(iter::once(limits.quota("Mount targets per VPC", Some(&network), in_network, 1)).chain(in_same_zone).collect())
}
