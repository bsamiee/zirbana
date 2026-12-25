use core::future::ready;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{
    self, CapacityReservation, CapacityReservationInstancePlatform, CapacityReservationState, CapacityReservationTenancy, CapacityReservationType, Filter, InstanceMatchCriteria, InstanceStateName,
    InstanceType, InstanceTypeInfo, Tenancy, VolumeType,
};
use futures::future::join3;
use futures::{TryFutureExt, TryStreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::prelude::ToPrimitive;
use zirbana_accounts::aws::{Account, items, read_error};
use zirbana_accounts::ec2::filter;
use zirbana_accounts::{ProviderError, Refusal, Scope, present};

use super::{Allowance, Order, Quota, QuotaScope, Reservation};
use crate::machines::Size;
use crate::machines::aws::{PROVIDER, performance};
use crate::offers::aws::{instance_type, instance_types, sells_on_demand};

// --- [VALUES] --------------------------------------------------------------------------

const ON_DEMAND: [(&str, &[&str]); 10] = [
    ("L-1216C47A", &["a", "c", "d", "h", "i", "im", "is", "m", "r", "t", "z"]),
    ("L-1945791B", &["inf"]),
    ("L-2C3B7624", &["trn"]),
    ("L-417A185B", &["p"]),
    ("L-43DA4232", &["u"]),
    ("L-6E869C2A", &["dl"]),
    ("L-7295265B", &["x"]),
    ("L-74FC7D96", &["f"]),
    ("L-DB2E81BA", &["g", "gr", "vt"]),
    ("L-F7808C92", &["hpc"]),
];

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Allowance for Account {
    async fn quotas(&self, order: Order<'_>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let client = Client::new(self.config());
        let quota = match order {
            Order::Machine(size) => {
                let size = size.name(PROVIDER)?;
                let counted = ON_DEMAND.into_iter().find(|(_, families)| families.contains(&family(size)));
                let (code, families) = counted.ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("no On-Demand quota is known for its family")))?;
                let spec = instance_type(self, self.region()?, size).await?.ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("the region lists no such instance type")))?;
                if !sells_on_demand(&spec) {
                    return Ok(Vec::new());
                }
                Quota { counts_reservations: true, ..counted_quota(self, ("ec2", code), running_vcpus(self, &client, families), vcpus(&spec), at).await? }
            }
            Order::Disk(disk) => {
                let (kind, ..) = performance(disk.kind);
                let code = match &kind {
                    VolumeType::Gp2 => "L-D18FCD1D",
                    VolumeType::Gp3 => "L-7A658B76",
                    VolumeType::Io1 => "L-FD252861",
                    VolumeType::Io2 => "L-09BD8365",
                    VolumeType::Sc1 => "L-17AF77E8",
                    VolumeType::St1 => "L-82ACEF56",
                    VolumeType::Standard => "L-9CF3C2EB",
                    _ => return Err(PROVIDER.refuse(&kind, Refusal::Unsupported("no storage quota is known for this kind of disk"))),
                };
                let volumes = client.describe_volumes().filters(filter("volume-type", kind.as_str())).max_results(1000).into_paginator().items().send();
                let sizes = items(volumes, "list the EBS volumes").map_ok(|volume| u64::try_from(volume.size()?).ok()).try_collect::<Vec<_>>();
                let quota = counted_quota(self, ("ebs", code), sizes.map_ok(|sizes| sizes.into_iter().sum()), PROVIDER.gibibytes(disk.bytes).ok(), at).await?;
                Quota { name: quota.name.replace("TiB", "GiB"), limit: quota.limit.saturating_mul(1 << 10), ..quota }
            }
            Order::Snapshot => {
                let snapshots = client.describe_snapshots().owner_ids("self").max_results(1000).into_paginator().items().send();
                let count = items(snapshots, "list the EBS snapshots").try_fold(0, |count, _| ready(Ok(count + 1)));
                counted_quota(self, ("ebs", "L-309BACF6"), count.map_ok(Some), Some(1), at).await?
            }
            Order::Address(_) => {
                let count = async {
                    let held = client.describe_addresses().send().await.map_err(read_error("list the Elastic IPs"))?;
                    Ok(u64::try_from(held.addresses().iter().filter(|held| held.public_ipv4_pool().is_none_or(|pool| pool == "amazon")).count()).ok())
                };
                counted_quota(self, ("ec2", "L-0263D0A3"), count, Some(1), at).await?
            }
        };
        Ok(vec![Ok(quota)])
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
        let open = capacity_reservations(&Client::new(self.config()), filters).await?.into_iter().filter(|row| {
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

async fn counted_quota(
    account: &Account,
    (service, code): (&str, &str),
    used: impl Future<Output = Result<Option<u64>, ProviderError>>,
    required: Option<u64>,
    observed: Timestamp,
) -> Result<Quota, ProviderError> {
    let client = aws_sdk_servicequotas::Client::new(account.config());
    let quota = async {
        match present(client.get_service_quota().service_code(service).quota_code(code).send().await.map_err(read_error("read the quota")))? {
            Some(answer) => Ok(answer.quota),
            None => client.get_aws_default_service_quota().service_code(service).quota_code(code).send().await.map(|answer| answer.quota).map_err(read_error("read the default quota")),
        }
    };
    let (owner, quota, used) = join3(account.account(), quota, used).await;
    let quota = quota?.ok_or_else(|| ProviderError::sdk(PROVIDER, "read the quota")(format!("the answer holds no quota {code} of {service}")))?;
    let owner = owner?.ok_or_else(|| ProviderError::incomplete(PROVIDER, "the account"))?;
    let scope = QuotaScope { provider: PROVIDER, account: owner, region: Some(account.region()?.to_owned()) };
    let counted = scope.quota(quota.quota_name().unwrap_or_default(), used?, quota.value().and_then(|limit| limit.to_u64()), required)?;
    Ok(Quota { observed: Some(observed), ..counted })
}

// --- [HOLDINGS]

fn family(size: &str) -> &str { size.split(|letter: char| !letter.is_ascii_lowercase()).next().unwrap_or_default() }

fn vcpus(spec: &InstanceTypeInfo) -> Option<u64> { spec.v_cpu_info()?.default_v_cpus()?.try_into().ok() }

async fn running_vcpus(account: &Account, client: &Client, families: &[&str]) -> Result<Option<u64>, ProviderError> {
    let kinds = Filter::builder().name("instance-type").set_values(Some(families.iter().map(|family| format!("{family}*")).collect())).build();
    let filters = vec![
        kinds.clone(),
        Filter::builder().name("instance-state-name").values(InstanceStateName::Pending.as_str()).values(InstanceStateName::Running.as_str()).build(),
        Filter::builder().name("tenancy").values(Tenancy::Default.as_str()).values(Tenancy::Dedicated.as_str()).build(),
    ];
    let launches = client.describe_instances().set_filters(Some(filters)).include_managed_resources(true).max_results(1000).into_paginator().items().send();
    let launches = items(launches, "list the running EC2 instances").try_collect::<Vec<_>>();
    let (owner, launches, reserved) = join3(account.account(), launches, capacity_reservations(client, vec![kinds])).await;
    let (owner, launches, reserved) = (owner?, launches?, reserved?);
    let unreserved = launches.iter().flat_map(types::Reservation::instances).filter(|held| held.instance_lifecycle().is_none() && held.capacity_reservation_id().is_none());
    let counted = reserved.iter().filter(|row| row.owner_id() == owner.as_deref() && !is_revocable(row)).filter(|row| {
        use CapacityReservationState::{Active, Assessing, Delayed, Pending, Scheduled};
        matches!(row.state(), Some(Active | Assessing | Delayed | Pending | Scheduled))
    });
    let counted = counted.filter_map(|row| Some((row.instance_type()?, row.total_instance_count().and_then(|count| u64::try_from(count).ok()))));
    let held = unreserved.filter_map(|held| Some((held.instance_type()?.as_str(), Some(1)))).chain(counted).filter(|(kind, _)| families.contains(&family(kind))).collect_vec();
    let specs = instance_types(client, held.iter().map(|&(kind, _)| kind).unique().map(InstanceType::from).collect()).await?;
    Ok(held.iter().map(|&(kind, count)| count?.checked_mul(vcpus(specs.get(kind)?)?)).sum())
}

async fn capacity_reservations(client: &Client, filters: Vec<Filter>) -> Result<Vec<CapacityReservation>, ProviderError> {
    let listed = client.describe_capacity_reservations().set_filters(Some(filters)).max_results(1000).into_paginator().items().send();
    items(listed, "list the EC2 Capacity Reservations").try_collect().await
}

fn is_revocable(row: &CapacityReservation) -> bool { row.interruptible() == Some(true) || row.reservation_type() == Some(&CapacityReservationType::CapacityBlock) }
