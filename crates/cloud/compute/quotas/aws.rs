use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{
    self, CapacityReservation, CapacityReservationInstancePlatform, CapacityReservationState, CapacityReservationTenancy, CapacityReservationType, Filter, InstanceMatchCriteria, InstanceStateName,
    InstanceType, Tenancy,
};
use aws_sdk_servicequotas::types::ServiceQuota;
use futures::future::join3;
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::prelude::ToPrimitive;
use zirbana_accounts::aws::{Account, account_id, read_error};
use zirbana_accounts::{ProviderError, Refusal, Scope, present};

use super::{Allowance, Quota, QuotaScope, Reservation};
use crate::machines::Size;
use crate::machines::aws::PROVIDER;
use crate::offers::aws::{instance_types, sells_on_demand};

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
    async fn quotas(&self, size: &Size, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let (size, region, client) = (size.name(PROVIDER)?, self.region()?, Client::new(self.config()));
        let counted = ON_DEMAND.into_iter().find(|(_, families)| families.contains(&family(size)));
        let (code, families) = counted.ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("no On-Demand quota is known for its family")))?;
        let (quota, launches, reserved) = join3(applied(self, code), running(&client), capacity_reservations(&client, None)).await;
        let ((quota, account), launches, reserved) = (quota?, launches?, reserved?);
        let instances = launches.iter().flat_map(types::Reservation::instances).filter(|held| held.instance_lifecycle().is_none());
        let owned = reserved.iter().filter(|row| row.owner_id() == Some(account.as_str()) && row.reservation_type() != Some(&CapacityReservationType::CapacityBlock));
        let held = instances.filter_map(|held| Some((held.instance_type()?.as_str(), Some(1)))).chain(owned.filter_map(|row| Some((row.instance_type()?, unused(row)))));
        let held = held.filter(|(kind, count)| families.contains(&family(kind)) && *count != Some(0)).collect::<Vec<_>>();
        let specs = instance_types(&client, held.iter().map(|(kind, _)| *kind).chain([size]).unique().map(InstanceType::from).collect()).await?;
        let spec = specs.get(size).ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("the region lists no such instance type")))?;
        let vcpus = |kind: &str| u64::try_from(specs.get(kind)?.v_cpu_info()?.default_v_cpus()?).ok();
        let quota = Quota {
            scope: QuotaScope { account, region: Some(region.to_owned()) },
            name: quota.quota_name.unwrap_or_default(),
            used: held.iter().map(|&(kind, count)| count?.checked_mul(vcpus(kind)?)).sum(),
            limit: quota.value.and_then(|limit| limit.to_u64()),
            required: vcpus(size),
            observed: Some(at),
        };
        Ok(sells_on_demand(spec).then(|| quota.complete(PROVIDER)).into_iter().collect())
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
        let open = capacity_reservations(&Client::new(self.config()), Some(filters)).await?.into_iter().filter(|row| {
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

async fn applied(account: &Account, code: &str) -> Result<(ServiceQuota, String), ProviderError> {
    let client = aws_sdk_servicequotas::Client::new(account.config());
    let applied = client.get_service_quota().service_code("ec2").quota_code(code).send().await.map_err(read_error("read the EC2 On-Demand quota"));
    let quota = match present(applied)? {
        Some(answer) => answer.quota,
        None => client.get_aws_default_service_quota().service_code("ec2").quota_code(code).send().await.map_err(read_error("read the default EC2 On-Demand quota"))?.quota,
    };
    let quota = quota.ok_or_else(|| ProviderError::sdk(PROVIDER, "read the EC2 On-Demand quota")(format!("the answer holds no quota {code}")))?;
    match quota.quota_arn().and_then(|arn| arn.split(':').nth(4)).filter(|id| !id.is_empty()).map(str::to_owned) {
        Some(id) => Ok((quota, id)),
        None => Ok((quota, account_id(account.config()).await?)),
    }
}

// --- [HOLDINGS]

fn family(size: &str) -> &str { size.split(|letter: char| !letter.is_ascii_lowercase()).next().unwrap_or_default() }

async fn running(client: &Client) -> Result<Vec<types::Reservation>, ProviderError> {
    let filters = vec![
        Filter::builder().name("instance-state-name").values(InstanceStateName::Pending.as_str()).values(InstanceStateName::Running.as_str()).build(),
        Filter::builder().name("tenancy").values(Tenancy::Default.as_str()).values(Tenancy::Dedicated.as_str()).build(),
    ];
    let listed = client.describe_instances().set_filters(Some(filters)).include_managed_resources(true).max_results(1000).into_paginator().items().send();
    listed.try_collect().await.map_err(read_error("list the running EC2 instances"))
}

async fn capacity_reservations(client: &Client, filters: Option<Vec<Filter>>) -> Result<Vec<CapacityReservation>, ProviderError> {
    client.describe_capacity_reservations().set_filters(filters).into_paginator().items().send().try_collect().await.map_err(read_error("list the EC2 Capacity Reservations"))
}

fn unused(row: &CapacityReservation) -> Option<u64> {
    let count = match row.state()? {
        CapacityReservationState::Active => row.available_instance_count(),
        CapacityReservationState::Assessing | CapacityReservationState::Delayed | CapacityReservationState::Pending | CapacityReservationState::Scheduled => row.total_instance_count(),
        _ => Some(0),
    };
    count?.try_into().ok()
}
