use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{
    self, CapacityReservation, CapacityReservationInstancePlatform, CapacityReservationState, CapacityReservationTenancy, CapacityReservationType, Filter, InstanceMatchCriteria, InstanceStateName,
    InstanceType, Tenancy,
};
use aws_sdk_servicequotas::types::ServiceQuota;
use futures::future::join4;
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::prelude::ToPrimitive;
use zirbana_accounts::aws::{Account, account_id, read_error};
use zirbana_accounts::{ProviderError, Refusal, Scope, present};

use super::{Allowance, Quota, QuotaScope, Reservation};
use crate::machines::Size;
use crate::machines::aws::PROVIDER;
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
    async fn quotas(&self, size: &Size, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let (size, region, client) = (size.name(PROVIDER)?, self.region()?, Client::new(self.config()));
        let counted = ON_DEMAND.into_iter().find(|(_, families)| families.contains(&family(size)));
        let (code, families) = counted.ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("no On-Demand quota is known for its family")))?;
        let kinds = Filter::builder().name("instance-type").set_values(Some(families.iter().map(|family| format!("{family}*")).collect())).build();
        let (quota, launches, reserved, spec) =
            join4(applied(self, code), running(&client, kinds.clone()), capacity_reservations(&client, vec![kinds]), instance_type(self, region, size)).await;
        let ((quota, account), launches, reserved) = (quota?, launches?, reserved?);
        let spec = spec?.ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("the region lists no such instance type")))?;
        let unreserved = launches.iter().flat_map(types::Reservation::instances).filter(|held| held.instance_lifecycle().is_none() && held.capacity_reservation_id().is_none());
        let owned = reserved.iter().filter(|row| row.owner_id() == Some(account.as_str()) && is_counted(row));
        let owned = owned.filter_map(|row| Some((row.instance_type()?, row.total_instance_count().and_then(|count| u64::try_from(count).ok()))));
        let held = unreserved.filter_map(|held| Some((held.instance_type()?.as_str(), Some(1)))).chain(owned).filter(|(kind, _)| families.contains(&family(kind))).collect::<Vec<_>>();
        let others = instance_types(&client, held.iter().map(|&(kind, _)| kind).filter(|&kind| kind != size).unique().map(InstanceType::from).collect()).await?;
        let vcpus = |kind: &str| u64::try_from(others.get(kind).or((kind == size).then_some(&spec))?.v_cpu_info()?.default_v_cpus()?).ok();
        let quota = Quota {
            scope: QuotaScope { account, region: Some(region.to_owned()) },
            name: quota.quota_name.unwrap_or_default(),
            used: held.iter().map(|&(kind, count)| count?.checked_mul(vcpus(kind)?)).sum(),
            limit: quota.value.and_then(|limit| limit.to_u64()),
            required: vcpus(size),
            observed: Some(at),
        };
        Ok(sells_on_demand(&spec).then(|| quota.complete(PROVIDER)).into_iter().collect())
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
