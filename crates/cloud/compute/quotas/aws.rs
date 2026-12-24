use async_trait::async_trait;
use aws_sdk_cloudwatch::types::{Dimension, Statistic};
use aws_sdk_ec2::types::{CapacityReservationInstancePlatform, CapacityReservationState, CapacityReservationTenancy, CapacityReservationType, Filter, InstanceMatchCriteria};
use aws_sdk_servicequotas::types::ServiceQuota;
use aws_smithy_types::DateTime;
use jiff::{SignedDuration, Timestamp};
use rust_decimal::prelude::ToPrimitive;
use zirbana_accounts::aws::{Account, read_error};
use zirbana_accounts::{ProviderError, Refusal, Scope};

use super::{Allowance, Quota, QuotaScope, Reservation};
use crate::machines::Size;
use crate::machines::aws::PROVIDER;
use crate::offers::aws::{hardware, instance_types, sells_on_demand};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Allowance for Account {
    async fn quotas(&self, size: &Size, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let size = size.name(PROVIDER)?;
        let types = instance_types(&aws_sdk_ec2::Client::new(self.config()), vec![size.into()]).await?;
        let spec = types.get(size).ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("the region lists no such instance type")))?;
        Ok(if sells_on_demand(spec) { vec![on_demand(self, size, hardware(spec).vcpus, at).await] } else { Vec::new() })
    }

    async fn reservations(&self, size: &Size, observed: Timestamp) -> Result<Vec<Reservation>, ProviderError> {
        let (size, selected) = (size.name(PROVIDER)?, self.location().zone.as_deref());
        let filters = [("state", CapacityReservationState::Active.as_str()), ("instance-type", size), ("tenancy", CapacityReservationTenancy::Default.as_str())];
        let filters = filters.into_iter().map(|(name, value)| Filter::builder().name(name).values(value).build()).collect();
        let rows = aws_sdk_ec2::Client::new(self.config()).describe_capacity_reservations().set_filters(Some(filters)).into_paginator().items().send().try_collect().await;
        let open = rows.map_err(read_error("observe available EC2 capacity reservation slots"))?.into_iter().filter(|row| {
            matches!(row.reservation_type(), None | Some(CapacityReservationType::Default))
                && row.interruptible() != Some(true)
                && row.instance_platform() == Some(&CapacityReservationInstancePlatform::LinuxUnix)
                && row.instance_match_criteria() == Some(&InstanceMatchCriteria::Open)
                && row.placement_group_arn().is_none()
                && row.outpost_arn().is_none()
                && (selected.is_none() || [row.availability_zone(), row.availability_zone_id()].contains(&selected))
        });
        let slots = open.filter_map(|row| {
            let zone = row.availability_zone_id.or(row.availability_zone)?;
            Some(Reservation { id: row.capacity_reservation_id?, account: row.owner_id?, zone, available: row.available_instance_count?.try_into().ok()?, observed })
        });
        Ok(slots.collect())
    }
}

async fn on_demand(account: &Account, size: &str, vcpus: Option<u32>, at: Timestamp) -> Result<Quota, ProviderError> {
    let quotas = aws_sdk_servicequotas::Client::new(account.config()).list_service_quotas().service_code("ec2").into_paginator().items().send().try_collect().await;
    let quotas = quotas.map_err(read_error("list the EC2 quotas"))?;
    let family = match size.split(|letter: char| !letter.is_ascii_alphabetic()).next().unwrap_or_default() {
        "u" => "high",
        family => family,
    };
    let matched = |quota: &ServiceQuota| {
        let families = quota.quota_name()?.strip_prefix("Running On-Demand ")?.strip_suffix(" instances")?.to_ascii_lowercase();
        families.split(|letter: char| !letter.is_ascii_alphabetic()).filter(|prefix| !prefix.is_empty() && family.starts_with(prefix)).map(str::len).max()
    };
    let named = quotas.iter().filter_map(|quota| Some((matched(quota)?, quota))).max_by_key(|(length, _)| *length);
    let (_, quota) = named.ok_or_else(|| ProviderError::sdk(PROVIDER, "identify the EC2 On-Demand quota")(format!("no quota names the family of {size}")))?;
    let (used, observed) = used(account, quota, at).await?.unzip();
    let owner = quota.quota_arn().and_then(|arn| arn.split(':').nth(4)).ok_or_else(|| ProviderError::incomplete(PROVIDER, size))?;
    let scope = QuotaScope { account: owner.to_owned(), region: account.location().region.clone() };
    let limit = quota.value().and_then(|limit| limit.to_u64());
    Quota { scope, name: quota.quota_name().unwrap_or_default().to_owned(), used, limit, required: vcpus.map(u64::from), observed: observed.flatten() }.complete(PROVIDER)
}

async fn used(account: &Account, quota: &ServiceQuota, at: Timestamp) -> Result<Option<(u64, Option<Timestamp>)>, ProviderError> {
    let Some(metric) = quota.usage_metric() else { return Ok(None) };
    let statistic = metric.metric_statistic_recommendation().map_or(Statistic::Maximum, Statistic::from);
    let dimensions = metric.metric_dimensions().into_iter().flatten().map(|(name, value)| Dimension::builder().name(name).value(value).build()).collect();
    let request = aws_sdk_cloudwatch::Client::new(account.config()).get_metric_statistics().set_namespace(metric.metric_namespace.clone()).set_metric_name(metric.metric_name.clone());
    let request = request.set_dimensions(Some(dimensions)).statistics(statistic).period(300);
    let request = request.start_time(DateTime::from_secs((at - SignedDuration::from_hours(1)).as_second())).end_time(DateTime::from_secs(at.as_second()));
    let answer = request.send().await.map_err(read_error("read EC2 quota usage"))?;
    let latest = answer.datapoints().iter().max_by_key(|point| point.timestamp().map(DateTime::secs));
    Ok(latest.and_then(|point| Some((point.maximum().or(point.sum()).or(point.average())?.ceil().to_u64()?, point.timestamp().and_then(|sampled| Timestamp::from_second(sampled.secs()).ok())))))
}
