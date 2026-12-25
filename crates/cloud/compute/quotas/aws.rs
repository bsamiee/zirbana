use core::future::ready;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{
    self, CapacityReservation, CapacityReservationInstancePlatform, CapacityReservationState, CapacityReservationTenancy, CapacityReservationType, Filter, InstanceMatchCriteria, InstanceStateName,
    InstanceType, Tenancy, VolumeType,
};
use futures::TryStreamExt;
use futures::future::{join, join4};
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::prelude::ToPrimitive;
use zirbana_accounts::aws::{Account, account_id, items, read_error};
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

const STORAGE: [(VolumeType, &str); 7] = [
    (VolumeType::Gp2, "L-D18FCD1D"),
    (VolumeType::Gp3, "L-7A658B76"),
    (VolumeType::Io1, "L-FD252861"),
    (VolumeType::Io2, "L-09BD8365"),
    (VolumeType::Sc1, "L-17AF77E8"),
    (VolumeType::St1, "L-82ACEF56"),
    (VolumeType::Standard, "L-9CF3C2EB"),
];

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Allowance for Account {
    async fn quotas(&self, order: Order<'_>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let client = Client::new(self.config());
        let quota = match order {
            Order::Machine(size) => on_demand(self, &client, size.name(PROVIDER)?, at).await?,
            Order::Disk(disk) => {
                let (kind, ..) = performance(disk.kind);
                let code = STORAGE.into_iter().find_map(|(held, code)| (held == kind).then_some(code));
                let code = code.ok_or_else(|| PROVIDER.refuse(&kind, Refusal::Unsupported("no storage quota is known for this kind of disk")))?;
                let volumes = client.describe_volumes().filters(filter("volume-type", kind.as_str())).max_results(1000).into_paginator().items().send();
                let (quota, volumes) = join(applied(self, ("ebs", code), at), items(volumes, "list the EBS volumes").try_collect::<Vec<_>>()).await;
                let (quota, volumes) = (quota?, volumes?);
                Some(Quota {
                    name: quota.name.replace("TiB", "GiB"),
                    used: volumes.iter().map(|volume| u64::try_from(volume.size()?).ok()).sum(),
                    limit: quota.limit.and_then(|tebibytes| tebibytes.checked_mul(1 << 10)),
                    required: PROVIDER.gibibytes(disk.bytes).ok(),
                    ..quota
                })
            }
            Order::Snapshot => {
                let snapshots = client.describe_snapshots().owner_ids("self").max_results(1000).into_paginator().items().send();
                let counted = items(snapshots, "list the EBS snapshots").try_fold(0, |count, _| ready(Ok(count + 1)));
                let (quota, used) = join(applied(self, ("ebs", "L-309BACF6"), at), counted).await;
                Some(Quota { used: Some(used?), ..quota? })
            }
            Order::Address(_) => {
                let (quota, held) = join(applied(self, ("ec2", "L-0263D0A3"), at), client.describe_addresses().send()).await;
                let held = held.map_err(read_error("list the Elastic IPs"))?;
                let used = held.addresses().iter().filter(|held| held.public_ipv4_pool().is_none_or(|pool| pool == "amazon")).count();
                Some(Quota { used: u64::try_from(used).ok(), ..quota? })
            }
        };
        Ok(quota.map(Quota::complete).into_iter().collect())
    }

    async fn reservations(&self, size: &Size, observed: Timestamp) -> Result<Vec<Reservation>, ProviderError> {
        let selected = self.location().zone.as_deref();
        let matching = [
            ("state", CapacityReservationState::Active.as_str()),
            ("instance-type", size.name(PROVIDER)?),
            ("instance-platform", CapacityReservationInstancePlatform::LinuxUnix.as_str()),
            ("tenancy", CapacityReservationTenancy::Default.as_str()),
            ("instance-match-criteria", InstanceMatchCriteria::Open.as_str()),
        ];
        let filters = matching.into_iter().map(|(name, value)| Filter::builder().name(name).values(value).build()).collect();
        let open = capacity_reservations(&Client::new(self.config()), filters).await?.into_iter().filter(|row| {
            row.reservation_type() != Some(&CapacityReservationType::CapacityBlock)
                && row.interruptible() != Some(true)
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

async fn on_demand(account: &Account, client: &Client, size: &str, at: Timestamp) -> Result<Option<Quota<Option<u64>>>, ProviderError> {
    let counted = ON_DEMAND.into_iter().find(|(_, families)| families.contains(&family(size)));
    let (code, families) = counted.ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("no On-Demand quota is known for its family")))?;
    let kinds = Filter::builder().name("instance-type").set_values(Some(families.iter().map(|family| format!("{family}*")).collect())).build();
    let reads = join4(applied(account, ("ec2", code), at), running(client, kinds.clone()), capacity_reservations(client, vec![kinds]), instance_type(account, account.region()?, size));
    let (quota, launches, reserved, spec) = reads.await;
    let (quota, launches, reserved) = (quota?, launches?, reserved?);
    let spec = spec?.ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("the region lists no such instance type")))?;
    let unreserved = launches.iter().flat_map(types::Reservation::instances).filter(|held| held.instance_lifecycle().is_none() && held.capacity_reservation_id().is_none());
    let owned = reserved.iter().filter(|row| row.owner_id() == Some(quota.scope.account.as_str()) && is_counted(row));
    let owned = owned.filter_map(|row| Some((row.instance_type()?, row.total_instance_count().and_then(|count| u64::try_from(count).ok()))));
    let held = unreserved.filter_map(|held| Some((held.instance_type()?.as_str(), Some(1)))).chain(owned).filter(|(kind, _)| families.contains(&family(kind))).collect::<Vec<_>>();
    let others = instance_types(client, held.iter().map(|&(kind, _)| kind).filter(|&kind| kind != size).unique().map(InstanceType::from).collect()).await?;
    let vcpus = |kind: &str| u64::try_from(others.get(kind).or((kind == size).then_some(&spec))?.v_cpu_info()?.default_v_cpus()?).ok();
    let used = held.iter().map(|&(kind, count)| count?.checked_mul(vcpus(kind)?)).sum();
    Ok(sells_on_demand(&spec).then(|| Quota { used, required: vcpus(size), counts_reservations: true, ..quota }))
}

async fn applied(account: &Account, (service, code): (&str, &str), at: Timestamp) -> Result<Quota<Option<u64>>, ProviderError> {
    let client = aws_sdk_servicequotas::Client::new(account.config());
    let applied = client.get_service_quota().service_code(service).quota_code(code).send().await.map_err(read_error("read the quota"));
    let quota = match present(applied)? {
        Some(answer) => answer.quota,
        None => client.get_aws_default_service_quota().service_code(service).quota_code(code).send().await.map_err(read_error("read the default quota"))?.quota,
    };
    let quota = quota.ok_or_else(|| ProviderError::sdk(PROVIDER, "read the quota")(format!("the answer holds no quota {code} of {service}")))?;
    let owner = match quota.quota_arn().and_then(|arn| arn.split(':').nth(4)).filter(|id| !id.is_empty()).map(str::to_owned) {
        Some(id) => id,
        None => account_id(account.config()).await?,
    };
    Ok(Quota {
        scope: QuotaScope { provider: PROVIDER, account: owner, region: Some(account.region()?.to_owned()) },
        name: quota.quota_name.unwrap_or_default(),
        used: None,
        limit: quota.value.and_then(|limit| limit.to_u64()),
        required: Some(1),
        observed: Some(at),
        counts_reservations: false,
    })
}

// --- [HOLDINGS]

fn family(size: &str) -> &str { size.split(|letter: char| !letter.is_ascii_lowercase()).next().unwrap_or_default() }

async fn running(client: &Client, kinds: Filter) -> Result<Vec<types::Reservation>, ProviderError> {
    let filters = vec![
        kinds,
        Filter::builder().name("instance-state-name").values(InstanceStateName::Pending.as_str()).values(InstanceStateName::Running.as_str()).build(),
        Filter::builder().name("tenancy").values(Tenancy::Default.as_str()).values(Tenancy::Dedicated.as_str()).build(),
    ];
    let listed = client.describe_instances().set_filters(Some(filters)).include_managed_resources(true).max_results(1000).into_paginator().items().send();
    listed.try_collect().await.map_err(read_error("list the running EC2 instances"))
}

async fn capacity_reservations(client: &Client, filters: Vec<Filter>) -> Result<Vec<CapacityReservation>, ProviderError> {
    let listed = client.describe_capacity_reservations().set_filters(Some(filters)).max_results(1000).into_paginator().items().send();
    listed.try_collect().await.map_err(read_error("list the EC2 Capacity Reservations"))
}

fn is_counted(row: &CapacityReservation) -> bool {
    match row.state() {
        Some(CapacityReservationState::Active | CapacityReservationState::Assessing | CapacityReservationState::Delayed | CapacityReservationState::Pending | CapacityReservationState::Scheduled) =>
            row.interruptible() != Some(true) && row.reservation_type() != Some(&CapacityReservationType::CapacityBlock),
        _ => false,
    }
}
