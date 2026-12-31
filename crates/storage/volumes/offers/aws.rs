use core::{future::ready, iter};

use async_trait::async_trait;
use aws_sdk_efs::Client;
use futures::future::{join, join3};
use futures::{TryFutureExt, TryStreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use zirbana_accounts::aws::{Account, PROVIDER, read_error};
use zirbana_accounts::quotas::Quota;
use zirbana_accounts::{Observation, ProviderError, Scope};
use zirbana_costs::prices::{Price, PriceList, Quantity, Query};
use zirbana_costs::{Gap, Partial, quotes::Quote};

use super::{Offers, Order, holder};
use crate::filesystems::aws::{every_mount_target, filesystems, without_snapshots};
use crate::filesystems::{Redundancy, Request, SharedFilesystem};
use crate::throughput::Throughput;

// --- [VALUES] --------------------------------------------------------------------------

const SERVICE: &str = "elasticfilesystem";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Offers for Account {
    async fn quote<'order>(&'order self, order: Order<'order>, at: Timestamp) -> Result<Quote<'order>, ProviderError> {
        match order {
            Order::Filesystem { request, current } => {
                let ordered = request.filesystem(current.map(|filesystem| &filesystem.observed));
                Ok(Quote::new(filesystem(self, ordered, at), filesystem_limits(self, request, current, at)))
            }
            Order::MountTarget { subnet, filesystem } => Ok(Quote::new(traffic(self, at), mount_target_limits(self, subnet, filesystem, at))),
            Order::Snapshot(filesystem) => Err(without_snapshots(filesystem)),
        }
    }
}

// --- [PRICES]

async fn filesystem(account: &Account, SharedFilesystem { redundancy, throughput, automatic_backups, .. }: SharedFilesystem, at: Timestamp) -> Result<Partial<Price>, ProviderError> {
    let (products, backups) = join(account.products(Query { service: "AmazonEFS", region: Some(account.region()?), .. }, at), backups(account, redundancy, automatic_backups, at)).await;
    let products = products?;
    let of = |subject: &str, quantity, attributes: &[(&str, &str)]| {
        let products = products.iter().filter(|product| attributes.iter().all(|(name, value)| product.has(name, value)));
        Partial::of(subject, products, quantity)
    };
    let class = match redundancy {
        Some(Redundancy::Zonal) => "One Zone-General Purpose",
        Some(Redundancy::Regional) | None => "General Purpose",
    };
    let throughput = match throughput {
        Some(Throughput::Bursting) => Vec::new(),
        Some(Throughput::Elastic) => ["Read", "Write"].map(|access| of("elastic throughput", Quantity::Metered, &[("storageClass", "EFS Storage"), ("accessType", access)])).into(),
        Some(Throughput::Provisioned(rate)) => vec![of("provisioned throughput", Quantity::Pieces(rate.get().into()), &[("throughputClass", "Provisioned")])],
        None => vec![Gap::Omitted("the order names no throughput mode, and EFS charges for each in its own way".to_owned()).into()],
    };
    Ok(iter::once(of("stored files", Quantity::Metered, &[("storageClass", class)])).chain(throughput).chain([backups.into()]).collect())
}

async fn backups(account: &Account, redundancy: Option<Redundancy>, automatic_backups: Option<bool>, at: Timestamp) -> Result<Option<Partial<Price>>, ProviderError> {
    let subject = match (automatic_backups, redundancy) {
        (Some(false), _) | (None, Some(Redundancy::Regional) | None) => return Ok(None),
        (Some(true), _) => "automatic backups",
        (None, Some(Redundancy::Zonal)) => "automatic backups, which AWS makes of a filesystem in one zone unless `automaticBackups` is false",
    };
    let terms = [("backup_service", "EFS"), ("operation", "Storage"), ("storagetype", "Warm"), ("vaulttype", "BackupVault")];
    let products = account.products(Query { service: "AWSBackup", region: Some(account.region()?), terms: &terms }, at).await?;
    let estimate = Partial::of(subject, products.iter(), Quantity::Metered);
    Ok(Some(Partial { items: estimate.items.into_iter().map(|price| Price { product: format!("{subject}: {}", price.product), ..price }).collect(), ..estimate }))
}

async fn traffic(account: &Account, at: Timestamp) -> Result<Partial<Price>, ProviderError> {
    let region = account.region()?;
    let terms = [("transferType", "IntraRegion"), ("fromRegionCode", region), ("toRegionCode", region)];
    let products = account.products(Query { service: "AWSDataTransfer", terms: &terms, .. }, at).await?;
    Ok([Price::free("a mount target").into(), Partial::of("traffic with machines of another zone", products.iter(), Quantity::Metered)].into_iter().collect())
}

// --- [LIMITS]

async fn filesystem_limits(account: &Account, request: Request<'_>, current: Option<&Observation<SharedFilesystem>>, at: Timestamp) -> Result<Partial<Quota>, ProviderError> {
    let filesystems = filesystems(Client::new(account.config()).describe_file_systems());
    let count = async { Ok::<_, ProviderError>(if current.is_none() { Some(filesystems.try_fold(0_u64, |count, _| ready(Ok(count + 1))).await?) } else { None }) };
    let (limits, count) = join(account.service_limits(SERVICE, at), count).await;
    let (limits, count) = (limits?, count?);
    let provisioned = request.throughput.and_then(Throughput::provisioned).map(|rate| limits.count("Provisioned throughput", current.map(holder).as_deref(), Some(0), Some(rate.get().into())));
    Ok(count.map(|count| limits.count("File systems per account", None, Some(count), Some(1))).into_iter().chain(provisioned.into_iter().filter_ok(Quota::is_exceeded)).collect())
}

async fn mount_target_limits(account: &Account, subnet: Option<&str>, filesystem: Option<&Observation<SharedFilesystem>>, at: Timestamp) -> Result<Partial<Quota>, ProviderError> {
    let Some(subnet) = subnet else { return Ok(Partial::default()) };
    let subnets = aws_sdk_ec2::Client::new(account.config()).describe_subnets().subnet_ids(subnet).send();
    let targets = every_mount_target(&Client::new(account.config())).try_collect::<Vec<_>>();
    let (limits, subnets, targets) = join3(account.service_limits(SERVICE, at), subnets.map_err(read_error), targets).await;
    let (limits, targets) = (limits?, targets?);
    let place = subnets?.subnets.into_iter().flatten().next().and_then(|subnet| subnet.vpc_id.zip(subnet.availability_zone_id));
    let (network, zone) = place.ok_or_else(|| ProviderError::incomplete(PROVIDER, subnet))?;
    let in_network = targets.iter().filter(|target| target.vpc_id.as_ref() == Some(&network)).count();
    let in_same_zone = filesystem.map(|filesystem| {
        let in_zone = targets.iter().filter(|target| target.file_system_id == filesystem.identity.id && target.availability_zone_id.as_ref() == Some(&zone));
        limits.count("Mount targets per Availability Zone", Some(&format!("{zone} {}", holder(filesystem))), Some(in_zone.count() as u64), Some(1))
    });
    Ok(iter::once(limits.count("Mount targets per VPC", Some(&network), Some(in_network as u64), Some(1))).chain(in_same_zone).collect())
}
