use core::{future::ready, iter};
use std::sync::Arc;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{
    self, CapacityReservation, CapacityReservationInstancePlatform, CapacityReservationState, CapacityReservationTenancy, CapacityReservationType, Filter, InstanceMatchCriteria, InstanceStateName,
    InstanceType, InstanceTypeInfo, Tenancy, Volume,
};
use aws_sdk_servicequotas::types::ServiceQuota;
use futures::future::{join, join3};
use futures::{Stream, StreamExt, TryFutureExt, TryStreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::prelude::ToPrimitive;
use zirbana_accounts::aws::{Account, items, read_error};
use zirbana_accounts::ec2::filter;
use zirbana_accounts::{ProviderError, Refusal, Scope};

use super::{Allowance, Order, Quota, QuotaScope, Reservation};
use crate::disks;
use crate::machines::Size;
use crate::machines::aws::{PROVIDER, performance};
use crate::offers::aws::{instance_type, instance_types, sells_on_demand};

// --- [TYPES] ---------------------------------------------------------------------------

struct Count {
    name: String,
    limit: Option<u64>,
    used: Option<u64>,
    required: Option<u64>,
}

impl Count {
    fn new(quota: &ServiceQuota, used: Option<u64>, required: Option<u64>) -> Self {
        Self { name: quota.quota_name().unwrap_or_default().to_owned(), limit: quota.value().and_then(|limit| limit.to_u64()), used, required }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Allowance for Account {
    fn quotas<'order>(&'order self, order: Order<'order>, at: Timestamp) -> BoxStream<'order, Result<Quota, ProviderError>> {
        let read = async move {
            let client = Client::new(self.config());
            let counts = async {
                match order {
                    Order::Machine(size) => on_demand(self, &client, size.name(PROVIDER)?).await,
                    Order::Disk(disk) => block_storage(self, &client, disk).await,
                    Order::Snapshot => {
                        let snapshots = client.describe_snapshots().owner_ids("self").max_results(1000).into_paginator().items().send();
                        counted(self, ("ebs", "Snapshots per Region"), items(snapshots, "list the EBS snapshots")).await
                    }
                    Order::Image => {
                        let images = client.describe_images().owners("self").max_results(1000).into_paginator().items().send();
                        counted(self, ("ec2", "AMIs"), items(images, "list the AMIs of the account")).await
                    }
                    Order::Address(_) => {
                        let read = client.describe_addresses().send().map_err(read_error("list the Elastic IPs"));
                        let addresses = read.map_ok(|answer| stream::iter(answer.addresses.unwrap_or_default()).map(Ok::<_, ProviderError>)).try_flatten_stream();
                        counted(self, ("ec2", "EC2-VPC Elastic IPs"), addresses.try_filter(|address| ready(address.public_ipv4_pool().is_none_or(|pool| pool == "amazon")))).await
                    }
                }
            };
            let (owner, counts) = join(self.account(), counts).await;
            let account = owner?.ok_or_else(|| ProviderError::incomplete(PROVIDER, "the account"))?;
            let scope = QuotaScope { provider: PROVIDER, account, region: Some(self.region()?.to_owned()) };
            let quota = move |Count { name, limit, used, required }| {
                let quota = scope.quota(&name, used, limit, required, at)?;
                Ok(Quota { counts_reservations: matches!(order, Order::Machine(_)), ..quota })
            };
            Ok::<_, ProviderError>(stream::iter(counts?).map(quota))
        };
        read.try_flatten_stream().boxed()
    }

    async fn reservations(&self, size: &Size, observed: Timestamp) -> Result<Vec<Reservation>, ProviderError> {
        let selected = self.location().zone.as_deref();
        let filters = vec![
            filter("state", CapacityReservationState::Active.as_str()),
            filter("instance-type", size.name(PROVIDER)?),
            filter("instance-platform", CapacityReservationInstancePlatform::LinuxUnix.as_str()),
            filter("tenancy", CapacityReservationTenancy::Default.as_str()),
            filter("instance-match-criteria", InstanceMatchCriteria::Open.as_str()),
        ];
        let open = capacity_reservations(&Client::new(self.config()), Some(filters)).await?.into_iter().filter(|row| {
            !is_revocable(row)
                && row.placement_group_arn().is_none()
                && row.outpost_arn().is_none()
                && (selected.is_none() || [row.availability_zone(), row.availability_zone_id()].contains(&selected))
        });
        let slots = open.filter_map(|row| {
            let available = u32::try_from(row.available_instance_count?).ok().filter(|&count| count > 0)?;
            Some(Reservation { id: row.capacity_reservation_id?, account: row.owner_id?, zone: row.availability_zone_id.or(row.availability_zone)?, available, observed })
        });
        Ok(slots.collect())
    }
}

// --- [LIMITS]

async fn limits(account: &Account, service: &str) -> Result<Arc<[ServiceQuota]>, ProviderError> {
    let read = async || {
        let client = aws_sdk_servicequotas::Client::new(account.config());
        let applied = items(client.list_service_quotas().service_code(service).into_paginator().items().send(), "list the applied quotas").try_collect::<Vec<_>>();
        let defaults = items(client.list_aws_default_service_quotas().service_code(service).into_paginator().items().send(), "list the default quotas").try_collect::<Vec<_>>();
        let (applied, defaults) = join(applied, defaults).await;
        Ok::<_, ProviderError>(applied?.into_iter().chain(defaults?).unique_by(|quota| quota.quota_code.clone()).collect())
    };
    account.cache.get(service, read).await
}

fn limit(quotas: &[ServiceQuota], is_named: impl Fn(&str) -> bool) -> Option<&ServiceQuota> { quotas.iter().find(|quota| quota.quota_name().is_some_and(&is_named)) }

async fn counted<T>(account: &Account, (service, name): (&str, &str), rows: impl Stream<Item = Result<T, ProviderError>> + Send) -> Result<Vec<Count>, ProviderError> {
    let (quotas, used) = join(limits(account, service), rows.try_fold(0, |count, _| ready(Ok(count + 1)))).await;
    let quotas = quotas?;
    let quota = limit(&quotas, |listed| listed == name).ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("Service Quotas lists no quota of this name")))?;
    Ok(vec![Count::new(quota, Some(used?), Some(1))])
}

// --- [MACHINES]

async fn on_demand(account: &Account, client: &Client, size: &str) -> Result<Vec<Count>, ProviderError> {
    let (quotas, spec) = join(limits(account, "ec2"), instance_type(account, account.region()?, size)).await;
    let (quotas, spec) = (quotas?, spec?.ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("the region lists no such instance type")))?);
    if !sells_on_demand(&spec) {
        return Ok(Vec::new());
    }
    let quota = on_demand_quota(&quotas, size).ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("Service Quotas lists no On-Demand quota for its family")))?;
    let is_counted = |kind: &str| on_demand_quota(&quotas, kind).is_some_and(|counted| counted.quota_code == quota.quota_code);
    let used = running_vcpus(account, client, is_counted).await?;
    Ok(vec![Count::new(quota, used, vcpus(&spec))])
}

fn on_demand_quota<'quotas>(quotas: &'quotas [ServiceQuota], size: &str) -> Option<&'quotas ServiceQuota> {
    let family = if size.starts_with('u') { "high memory" } else { size };
    let counting = quotas.iter().filter_map(|quota| {
        let classes = quota.quota_name()?.strip_prefix("Running On-Demand ")?.strip_suffix(" instances")?.to_ascii_lowercase();
        let class = classes.split(|letter: char| !letter.is_ascii_alphanumeric()).filter(|class| !class.is_empty() && family.starts_with(class)).map(str::len).max()?;
        Some((class, quota))
    });
    counting.max_by_key(|(class, _)| *class).map(|(_, quota)| quota)
}

fn vcpus(spec: &InstanceTypeInfo) -> Option<u64> { spec.v_cpu_info()?.default_v_cpus()?.try_into().ok() }

async fn running_vcpus(account: &Account, client: &Client, is_counted: impl Fn(&str) -> bool + Send) -> Result<Option<u64>, ProviderError> {
    let filters = vec![
        Filter::builder().name("instance-state-name").values(InstanceStateName::Pending.as_str()).values(InstanceStateName::Running.as_str()).build(),
        Filter::builder().name("tenancy").values(Tenancy::Default.as_str()).values(Tenancy::Dedicated.as_str()).build(),
    ];
    let launches = client.describe_instances().set_filters(Some(filters)).include_managed_resources(true).max_results(1000).into_paginator().items().send();
    let launches = items(launches, "list the running EC2 instances").try_collect::<Vec<_>>();
    let (owner, launches, reserved) = join3(account.account(), launches, capacity_reservations(client, None)).await;
    let (owner, launches, reserved) = (owner?, launches?, reserved?);
    let unreserved = launches.iter().flat_map(types::Reservation::instances).filter(|instance| instance.instance_lifecycle().is_none() && instance.capacity_reservation_id().is_none());
    let counted = reserved.iter().filter(|row| row.owner_id() == owner.as_deref() && !is_revocable(row)).filter(|row| {
        use CapacityReservationState::{Active, Assessing, Delayed, Pending, Scheduled};
        matches!(row.state(), Some(Active | Assessing | Delayed | Pending | Scheduled))
    });
    let counted = counted.filter_map(|row| Some((row.instance_type()?, row.total_instance_count().and_then(|count| u64::try_from(count).ok()))));
    let running = unreserved.filter_map(|instance| Some((instance.instance_type()?.as_str(), Some(1)))).chain(counted).filter(|(kind, _)| is_counted(kind)).collect_vec();
    let specs = instance_types(client, running.iter().map(|&(kind, _)| kind).unique().map(InstanceType::from).collect()).await?;
    Ok(running.iter().map(|&(kind, count)| count?.checked_mul(vcpus(specs.get(kind)?)?)).sum())
}

async fn capacity_reservations(client: &Client, filters: Option<Vec<Filter>>) -> Result<Vec<CapacityReservation>, ProviderError> {
    let reservations = client.describe_capacity_reservations().set_filters(filters).max_results(1000).into_paginator().items().send();
    items(reservations, "list the EC2 Capacity Reservations").try_collect().await
}

fn is_revocable(row: &CapacityReservation) -> bool { row.interruptible() == Some(true) || row.reservation_type() == Some(&CapacityReservationType::CapacityBlock) }

// --- [DISKS]

async fn block_storage(account: &Account, client: &Client, disk: disks::Request<'_>) -> Result<Vec<Count>, ProviderError> {
    let (kind, iops, _) = performance(disk.kind);
    let volumes = client.describe_volumes().filters(filter("volume-type", kind.as_str())).max_results(1000).into_paginator().items().send();
    let (quotas, volumes) = join(limits(account, "ebs"), items(volumes, "list the EBS volumes").try_collect::<Vec<_>>()).await;
    let (quotas, volumes) = (quotas?, volumes?);
    let used = |measure: fn(&Volume) -> Option<i32>| volumes.iter().map(|volume| u64::try_from(measure(volume)?).ok()).sum::<Option<u64>>();
    let storage = limit(&quotas, |name| name.starts_with("Storage for ") && name.ends_with(&format!("({kind}) volumes, in TiB")));
    let storage = storage.ok_or_else(|| PROVIDER.refuse(&kind, Refusal::Unsupported("Service Quotas lists no storage quota for this kind of disk")))?;
    let tebibytes = Count::new(storage, used(Volume::size), PROVIDER.gibibytes(disk.bytes).ok());
    let gibibytes = Count { name: tebibytes.name.replace("TiB", "GiB"), limit: tebibytes.limit.and_then(|limit| limit.checked_mul(1 << 10)), ..tebibytes };
    let rate = limit(&quotas, |name| name.starts_with("IOPS for ") && name.ends_with(&format!("({kind}) volumes"))).zip(iops);
    let rate = rate.map(|(quota, required)| Count::new(quota, used(Volume::iops), required.try_into().ok()));
    Ok(iter::once(gibibytes).chain(rate).collect())
}
