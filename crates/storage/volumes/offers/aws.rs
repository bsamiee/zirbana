use core::{future::ready, iter};

use async_trait::async_trait;
use aws_sdk_efs::Client;
use futures::future::{join, join3};
use futures::{TryFutureExt, TryStreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use zirbana_accounts::aws::{Account, ServiceQuotas, read_error};
use zirbana_accounts::quotas::Quota;
use zirbana_accounts::{Observation, ProviderError, Scope};
use zirbana_costs::Gap;
use zirbana_costs::prices::{Estimate, Price, PriceList, Query};

use super::{Offers, Order, holder, resulting};
use crate::filesystems::aws::{PROVIDER, every_mount_target, filesystems, without_snapshots};
use crate::filesystems::{Redundancy, Request, SharedFilesystem, Throughput};

// --- [VALUES] --------------------------------------------------------------------------

const SERVICE: &str = "elasticfilesystem";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Offers for Account {
    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        match order {
            Order::Filesystem { request, current } => filesystem(self, resulting(request, current), at).await,
            Order::MountTarget { .. } => traffic(self, at).await.map(|traffic| [Estimate::free("a mount target"), traffic].into_iter().sum()),
            Order::Snapshot(filesystem) => Err(without_snapshots(filesystem)),
        }
    }

    async fn quotas(&self, order: Order<'_>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        match order {
            Order::Filesystem { request, current } => filesystem_quotas(self, request, current, at).await,
            Order::MountTarget { subnet: Some(subnet), filesystem } => mount_target_quotas(self, subnet, filesystem, at).await,
            Order::MountTarget { subnet: None, .. } | Order::Snapshot(_) => Ok(Vec::new()),
        }
    }
}

// --- [PRICES]

async fn filesystem(account: &Account, request: Request<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
    let (products, backups) = join(account.products(Query { service: "AmazonEFS", region: Some(account.region()?), .. }, at), backups(account, request, at)).await;
    let products = products?;
    let of = |subject: &str, attributes: &[(&str, &str)]| Estimate::of(subject, products.iter().filter(|product| attributes.iter().all(|(name, value)| product.has(name, value))));
    let class = match request.redundancy {
        Redundancy::Regional => "General Purpose",
        Redundancy::Zonal => "One Zone-General Purpose",
    };
    let throughput = match request.throughput {
        Some(Throughput::Bursting) => Vec::new(),
        Some(Throughput::Elastic) => ["Read", "Write"].map(|access| of("elastic throughput", &[("storageClass", "EFS Storage"), ("accessType", access)])).into(),
        Some(Throughput::Provisioned(rate)) => vec![of("provisioned throughput", &[("throughputClass", "Provisioned")]).times(rate.get().into())],
        None => vec![Gap::Omitted("the order names no throughput mode, and EFS charges for each in its own way".to_owned()).into()],
    };
    Ok(iter::once(of("stored files", &[("storageClass", class)])).chain(throughput).chain(backups.unwrap_or_else(|error| Some(Estimate::unknown(&error)))).sum())
}

async fn backups(account: &Account, request: Request<'_>, at: Timestamp) -> Result<Option<Estimate>, ProviderError> {
    let subject = match (request.automatic_backups, request.redundancy) {
        (Some(false), _) | (None, Redundancy::Regional) => return Ok(None),
        (Some(true), _) => "automatic backups",
        (None, Redundancy::Zonal) => "automatic backups, which AWS makes of a filesystem in one zone unless `automaticBackups` is false",
    };
    let terms = [("backup_service", "EFS"), ("operation", "Storage"), ("storagetype", "Warm"), ("vaulttype", "BackupVault")];
    let products = account.products(Query { service: "AWSBackup", region: Some(account.region()?), terms: &terms }, at).await?;
    let estimate = Estimate::of(subject, products.iter());
    Ok(Some(Estimate { prices: estimate.prices.into_iter().map(|price| Price { product: format!("{subject}: {}", price.product), ..price }).collect(), ..estimate }))
}

async fn traffic(account: &Account, at: Timestamp) -> Result<Estimate, ProviderError> {
    let region = account.region()?;
    let terms = [("transferType", "IntraRegion"), ("fromRegionCode", region), ("toRegionCode", region)];
    let products = account.products(Query { service: "AWSDataTransfer", terms: &terms, .. }, at).await;
    Ok(Estimate::new("traffic with machines of another zone", &products, |_| true))
}

// --- [LIMITS]

async fn filesystem_quotas(account: &Account, request: Request<'_>, current: Option<&Observation<SharedFilesystem>>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let filesystems = filesystems(Client::new(account.config()).describe_file_systems());
    let count = async { Ok::<_, ProviderError>(if current.is_none() { Some(filesystems.try_fold(0_u64, |count, _| ready(Ok(count + 1))).await?) } else { None }) };
    let (limits, count) = join(ServiceQuotas::read(account, SERVICE, at), count).await;
    let (limits, count) = (limits?, count?);
    let provisioned = request.throughput.and_then(Throughput::provisioned).map(|rate| limits.quota("Provisioned throughput", current.map(holder).as_deref(), Some(0), Some(rate.get().into())));
    Ok(count.map(|count| limits.quota("File systems per account", None, Some(count), Some(1))).into_iter().chain(provisioned.into_iter().filter_ok(Quota::is_exceeded)).collect())
}

async fn mount_target_quotas(account: &Account, subnet: &str, filesystem: Option<&Observation<SharedFilesystem>>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let subnets = aws_sdk_ec2::Client::new(account.config()).describe_subnets().subnet_ids(subnet).send();
    let targets = every_mount_target(&Client::new(account.config())).try_collect::<Vec<_>>();
    let (limits, subnets, targets) = join3(ServiceQuotas::read(account, SERVICE, at), subnets.map_err(read_error), targets).await;
    let (limits, targets) = (limits?, targets?);
    let place = subnets?.subnets.into_iter().flatten().next().and_then(|subnet| subnet.vpc_id.zip(subnet.availability_zone_id));
    let (network, zone) = place.ok_or_else(|| ProviderError::incomplete(PROVIDER, subnet))?;
    let in_network = targets.iter().filter(|target| target.vpc_id.as_ref() == Some(&network)).count();
    let in_same_zone = filesystem.map(|filesystem| {
        let in_zone = targets.iter().filter(|target| target.file_system_id == filesystem.identity.id && target.availability_zone_id.as_ref() == Some(&zone));
        limits.quota("Mount targets per Availability Zone", Some(&format!("{zone} {}", holder(filesystem))), Some(in_zone.count() as u64), Some(1))
    });
    Ok(iter::once(limits.quota("Mount targets per VPC", Some(&network), Some(in_network as u64), Some(1))).chain(in_same_zone).collect())
}
