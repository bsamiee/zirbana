use std::collections::BTreeMap;

use aws_sdk_cloudwatch::operation::get_metric_data::GetMetricDataOutput;
use aws_sdk_cloudwatch::primitives::DateTime;
use aws_sdk_cloudwatch::types::{Dimension, Metric, MetricDataQuery, MetricStat, ScanBy, StatusCode};
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{CapacityReservationState, CapacityReservationType, Filter, InstanceLifecycleType, InstanceStateName, InstanceType, Placement, Reservation, Tenancy};
use futures::future;
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::prelude::ToPrimitive;
use zirbana_accounts::aws::read_error;
use zirbana_accounts::{Provider, ProviderError};

use super::{Quota, QuotaScope};
use crate::machines::aws::Machines;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn read(machines: &Machines, kind: &InstanceType, vcpus: Option<u32>, at: Timestamp) -> Result<Quota, ProviderError> {
    let provider = Provider::Aws;
    let code = quota_code(kind.as_str()).ok_or_else(|| ProviderError::sdk(provider, "identify the EC2 On-Demand quota")(format!("no vCPU quota mapping for {}", kind.as_str())))?;
    let quotas = aws_sdk_servicequotas::Client::new(&machines.config);
    let response = quotas.get_service_quota().service_code("ec2").quota_code(code).send().await.map_err(read_error("read the applied EC2 On-Demand quota"))?;
    let missing = |field| ProviderError::sdk(provider, "read the applied EC2 On-Demand quota")(format!("{code} did not report {field}"));
    let quota = response.quota().ok_or_else(|| missing("a quota"))?;
    let scope = quota
        .quota_arn()
        .and_then(|arn| {
            let ("arn", _, "servicequotas", region, account, _) = arn.splitn(6, ':').collect_tuple()? else { return None };
            (!account.is_empty() && !region.is_empty()).then(|| QuotaScope { account: account.to_owned(), region: Some(region.to_owned()) })
        })
        .ok_or_else(|| missing("its account and Region ARN"))?;
    let limit = quota.value().and_then(|limit| limit.to_u64()).ok_or_else(|| missing("an applied limit"))?;
    let required = vcpus.map(u64::from).ok_or_else(|| missing("the instance type's vCPU count"))?;
    let name = quota.quota_name().unwrap_or(code);
    let sample = async {
        let metric = quota.usage_metric().ok_or_else(|| missing("a usage metric"))?;
        let namespace = metric.metric_namespace().ok_or_else(|| missing("the metric namespace"))?;
        let metric_name = metric.metric_name().ok_or_else(|| missing("the metric name"))?;
        let dimensions =
            metric.metric_dimensions().ok_or_else(|| missing("the metric dimensions"))?.iter().map(|(dimension, value)| Dimension::builder().name(dimension).value(value).build()).collect();
        let stat = metric.metric_statistic_recommendation().filter(|stat| matches!(*stat, "Maximum" | "Sum")).ok_or_else(|| missing("a supported usage statistic"))?;
        let measurement = Metric::builder().namespace(namespace).metric_name(metric_name).set_dimensions(Some(dimensions)).build();
        let query_metric = MetricStat::builder().metric(measurement).period(60).stat(stat).build();
        let query = MetricDataQuery::builder().id("usage").metric_stat(query_metric).return_data(true).build();
        let end = at.as_second();
        let window_start = end.saturating_sub(60 * 10);
        let usage = aws_sdk_cloudwatch::Client::new(&machines.config)
            .get_metric_data()
            .metric_data_queries(query)
            .scan_by(ScanBy::TimestampDescending)
            .start_time(DateTime::from_secs(window_start))
            .end_time(DateTime::from_secs(end))
            .into_paginator()
            .send()
            .try_collect()
            .await
            .map_err(read_error("read EC2 On-Demand vCPU usage"))?;
        let results = usage.iter().flat_map(GetMetricDataOutput::metric_data_results).filter(|row| row.id() == Some("usage")).collect::<Vec<_>>();
        let best = results
            .iter()
            .filter(|row| row.status_code().is_some_and(|status| matches!(status, StatusCode::Complete | StatusCode::PartialData)))
            .flat_map(|row| row.timestamps().iter().zip(row.values()))
            .filter_map(|(timestamp, count)| Some((timestamp, count.ceil().to_u64()?)))
            .max_by_key(|(timestamp, _)| *timestamp)
            .map(|(_, used)| used);
        match best {
            Some(used) => Ok(Some(used)),
            None => results
                .into_iter()
                .find_map(|row| match row.status_code() {
                    Some(status @ (StatusCode::Forbidden | StatusCode::InternalError)) => {
                        let messages = row
                            .messages()
                            .iter()
                            .filter_map(|message| match (message.code(), message.value()) {
                                (Some(message_code), Some(value)) => Some(format!("{message_code}: {value}")),
                                (Some(text), None) | (None, Some(text)) => Some(text.to_owned()),
                                (None, None) => None,
                            })
                            .join("; ");
                        let detail = if messages.is_empty() { format!("CloudWatch returned {}", status.as_str()) } else { format!("CloudWatch returned {} ({messages})", status.as_str()) };
                        let http_status = matches!(status, StatusCode::Forbidden).then_some(reqwest::StatusCode::FORBIDDEN);
                        Some(ProviderError::Sdk { provider, operation: "read EC2 On-Demand vCPU usage", status: http_status, code: Some(status.as_str().to_owned()), source: detail.into() })
                    }
                    _ => None,
                })
                .map_or(Ok(None), Err),
        }
    };
    let used = match sample.await {
        Ok(Some(used)) => used,
        other => used(&machines.client, code, &scope.account).await.map_err(|error| {
            let metric = other.err().map_or_else(|| "no recent usage datapoint".to_owned(), |failure: ProviderError| failure.to_string());
            let error_code = match &error {
                ProviderError::Sdk { code: inner_code, .. } => inner_code.clone(),
                _ => None,
            };
            ProviderError::Sdk {
                provider,
                operation: "read EC2 On-Demand vCPU usage",
                status: error.status(),
                code: error_code,
                source: format!("{name} has an applied limit of {limit}, {metric}: {error}").into(),
            }
        })?,
    };
    Ok(Quota { scope, name: name.to_owned(), used, limit, required })
}

async fn used(client: &Client, quota: &str, account: &str) -> Result<u64, ProviderError> {
    let missing = ProviderError::sdk(Provider::Aws, "calculate EC2 quota usage from inventory");
    let states = Filter::builder().name("instance-state-name").values(InstanceStateName::Pending.as_str()).values(InstanceStateName::Running.as_str()).build();
    let reservations = Filter::builder()
        .name("state")
        .set_values(Some(
            [CapacityReservationState::Assessing, CapacityReservationState::Scheduled, CapacityReservationState::Pending, CapacityReservationState::Active, CapacityReservationState::Delayed]
                .into_iter()
                .map(|state| state.as_str().to_owned())
                .collect(),
        ))
        .build();
    let instances = async { client.describe_instances().filters(states).into_paginator().items().send().try_collect().await.map_err(read_error("list running EC2 instances")) };
    let reservations =
        async { client.describe_capacity_reservations().filters(reservations).into_paginator().items().send().try_collect().await.map_err(read_error("list EC2 capacity reservations")) };
    let (instances, reservations) = future::join(instances, reservations).await;
    let class = |name: &str| match quota_code(name) {
        Some(class) => Ok(class == quota),
        None if name.starts_with("mac") => Ok(false),
        None => Err(missing(format!("{name} has no known On-Demand quota class"))),
    };
    let mut counts = BTreeMap::<String, u64>::new();
    for instance in instances?.iter().flat_map(Reservation::instances) {
        if matches!(instance.instance_lifecycle(), Some(InstanceLifecycleType::Spot | InstanceLifecycleType::CapacityBlock))
            || instance.placement().and_then(Placement::tenancy) == Some(&Tenancy::Host)
        {
            continue;
        }
        let name = instance.instance_type().map(InstanceType::as_str).ok_or_else(|| missing("an active instance omitted its type".to_owned()))?;
        if class(name)? {
            *counts.entry(name.to_owned()).or_default() += 1;
        }
    }
    for reservation in reservations?.iter().filter(|reservation| reservation.reservation_type() != Some(&CapacityReservationType::CapacityBlock) && reservation.owner_id() == Some(account)) {
        let name = reservation.instance_type().ok_or_else(|| missing("a capacity reservation omitted its instance type".to_owned()))?;
        if class(name)? {
            let slots = match reservation.state() {
                Some(CapacityReservationState::Active) => reservation.available_instance_count(),
                _ => reservation.total_instance_count(),
            }
            .and_then(|count| u64::try_from(count).ok())
            .ok_or_else(|| missing(format!("reservation for {name} omitted its instance count")))?;
            *counts.entry(name.to_owned()).or_default() += slots;
        }
    }
    if counts.is_empty() {
        return Ok(0);
    }
    let names = counts.keys().map(|name| InstanceType::from(name.as_str())).collect::<Vec<_>>();
    let offerings = future::join_all(names.chunks(100).map(async |batch| {
        client
            .describe_instance_types()
            .set_instance_types(Some(batch.to_vec()))
            .include_unsupported_in_region(true)
            .into_paginator()
            .items()
            .send()
            .try_collect()
            .await
            .map_err(read_error("read instance types for quota usage"))
    }))
    .await
    .into_iter()
    .collect::<Result<Vec<_>, _>>()?;
    let cores = offerings.iter().flatten().filter_map(|sku| Some((sku.instance_type()?.as_str(), u64::try_from(sku.v_cpu_info()?.default_v_cpus()?).ok()?))).collect::<BTreeMap<_, _>>();
    counts.into_iter().try_fold(0_u64, |total, (name, count)| {
        let used = cores.get(name.as_str()).and_then(|cores| cores.checked_mul(count)).and_then(|used| used.checked_add(total));
        used.ok_or_else(|| missing(format!("{name} omitted its vCPU count or exceeds the representable quota")))
    })
}

fn quota_code(sku: &str) -> Option<&'static str> {
    let family = sku.split_once('.').map_or(sku, |(family, _)| family);
    let prefix = family.split(|character: char| character == '-' || character.is_ascii_digit()).next().unwrap_or(family);
    Some(match prefix {
        "dl" => "L-6E869C2A",
        "f" => "L-74FC7D96",
        "g" | "gr" | "vt" => "L-DB2E81BA",
        "hpc" => "L-F7808C92",
        "u" => "L-43DA4232",
        "inf" => "L-1945791B",
        "p" => "L-417A185B",
        "trn" => "L-2C3B7624",
        "x" => "L-7295265B",
        "a" | "c" | "d" | "h" | "i" | "im" | "is" | "m" | "r" | "t" | "z" => "L-1216C47A",
        _ => return None,
    })
}
