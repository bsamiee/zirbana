use aws_sdk_cloudwatch::types::{Dimension, Statistic};
use aws_sdk_servicequotas::types::ServiceQuota;
use aws_smithy_types::DateTime;
use jiff::{SignedDuration, Timestamp};
use rust_decimal::prelude::ToPrimitive;
use zirbana_accounts::aws::{Account, read_error};
use zirbana_accounts::{ProviderError, Scope};

use super::{Quota, QuotaScope};
use crate::machines::aws::PROVIDER;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn read(account: &Account, size: &str, vcpus: Option<u32>, at: Timestamp) -> Result<Quota, ProviderError> {
    let quotas = aws_sdk_servicequotas::Client::new(account.config()).list_service_quotas().service_code("ec2").into_paginator().items().send().try_collect().await;
    let quotas: Vec<ServiceQuota> = quotas.map_err(read_error("list the EC2 quotas"))?;
    let quota = on_demand(&quotas, size)?;
    let name = quota.quota_name().unwrap_or_default();
    let missing = |field| ProviderError::sdk(PROVIDER, "read the EC2 On-Demand quota")(format!("{name} did not report {field}"));
    let owner = quota.quota_arn().and_then(|arn| arn.split(':').nth(4)).filter(|owner| !owner.is_empty()).ok_or_else(|| missing("its account"))?;
    let limit = quota.value().and_then(|limit| limit.to_u64()).ok_or_else(|| missing("an applied limit"))?;
    let required = vcpus.map(u64::from).ok_or_else(|| missing("the instance type's vCPU count"))?;
    let (used, observed) = used(account, quota, at).await?.ok_or_else(|| missing("a recent usage"))?;
    Ok(Quota { scope: QuotaScope { account: owner.to_owned(), region: account.location().region.clone() }, name: name.to_owned(), used, limit, required, observed })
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

fn on_demand<'quotas>(quotas: &'quotas [ServiceQuota], size: &str) -> Result<&'quotas ServiceQuota, ProviderError> {
    let family = match size.split(|letter: char| !letter.is_ascii_alphabetic()).next().unwrap_or_default() {
        "u" => "high",
        family => family,
    };
    let matched = |quota: &ServiceQuota| {
        let families = quota.quota_name()?.strip_prefix("Running On-Demand ")?.strip_suffix(" instances")?.to_ascii_lowercase();
        families.split(|letter: char| !letter.is_ascii_alphabetic()).filter(|prefix| !prefix.is_empty() && family.starts_with(prefix)).map(str::len).max()
    };
    let named = quotas.iter().filter_map(|quota| Some((matched(quota)?, quota))).max_by_key(|(length, _)| *length);
    named.map(|(_, quota)| quota).ok_or_else(|| ProviderError::sdk(PROVIDER, "identify the EC2 On-Demand quota")(format!("no quota names the family of {size}")))
}
