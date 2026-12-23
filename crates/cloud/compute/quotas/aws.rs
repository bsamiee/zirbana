use std::collections::BTreeMap;

use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{CapacityReservationState, CapacityReservationType, Filter, InstanceLifecycleType, InstanceStateName, InstanceType, Placement, Reservation, Tenancy};
use aws_sdk_servicequotas::types::ServiceQuota;
use futures::future;
use itertools::Itertools;
use rust_decimal::prelude::ToPrimitive;
use zirbana_accounts::aws::read_error;
use zirbana_accounts::{Provider, ProviderError};

use super::{Quota, QuotaScope};
use crate::machines::aws::Machines;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn read(machines: &Machines, vcpus: Option<u32>) -> Result<Quota, ProviderError> {
    let quotas = aws_sdk_servicequotas::Client::new(&machines.region.config).list_service_quotas().service_code("ec2").into_paginator().items().send().try_collect().await;
    let quotas: Vec<ServiceQuota> = quotas.map_err(read_error("list the EC2 quotas"))?;
    let quota = on_demand(&quotas, &machines.instance_type)?;
    let name = quota.quota_name().unwrap_or_default();
    let missing = |field| ProviderError::sdk(Provider::Aws, "read the EC2 On-Demand quota")(format!("{name} did not report {field}"));
    let account = quota.quota_arn().and_then(|arn| arn.split(':').nth(4)).filter(|account| !account.is_empty()).ok_or_else(|| missing("its account"))?;
    let limit = quota.value().and_then(|limit| limit.to_u64()).ok_or_else(|| missing("an applied limit"))?;
    let required = vcpus.map(u64::from).ok_or_else(|| missing("the instance type's vCPU count"))?;
    let used = used(&machines.region.client, &quotas, quota, account).await?;
    Ok(Quota { scope: QuotaScope { account: account.to_owned(), region: Some(machines.region.name().to_owned()) }, name: name.to_owned(), used, limit, required })
}

async fn used(client: &Client, quotas: &[ServiceQuota], quota: &ServiceQuota, account: &str) -> Result<u64, ProviderError> {
    let missing = ProviderError::sdk(Provider::Aws, "calculate EC2 quota usage from inventory");
    let states = [InstanceStateName::Pending, InstanceStateName::Running].map(|state| state.as_str().to_owned()).to_vec();
    let open = [CapacityReservationState::Assessing, CapacityReservationState::Scheduled, CapacityReservationState::Pending, CapacityReservationState::Active, CapacityReservationState::Delayed]
        .map(|state| state.as_str().to_owned())
        .to_vec();
    let instances = client.describe_instances().filters(Filter::builder().name("instance-state-name").set_values(Some(states)).build()).into_paginator().items().send().try_collect();
    let reservations = client.describe_capacity_reservations().filters(Filter::builder().name("state").set_values(Some(open)).build()).into_paginator().items().send().try_collect();
    let (instances, reservations) = future::join(instances, reservations).await;
    let instances = instances.map_err(read_error("list running EC2 instances"))?;
    let reservations = reservations.map_err(read_error("list EC2 capacity reservations"))?;
    let running = instances
        .iter()
        .flat_map(Reservation::instances)
        .filter(|instance| {
            !matches!(instance.instance_lifecycle(), Some(InstanceLifecycleType::Spot | InstanceLifecycleType::CapacityBlock))
                && instance.placement().and_then(Placement::tenancy) != Some(&Tenancy::Host)
        })
        .map(|instance| (instance.instance_type().map(InstanceType::as_str), Some(1)));
    let reserved = reservations.iter().filter(|held| held.reservation_type() != Some(&CapacityReservationType::CapacityBlock) && held.owner_id() == Some(account)).map(|held| {
        let count = if held.state() == Some(&CapacityReservationState::Active) { held.available_instance_count() } else { held.total_instance_count() };
        (held.instance_type(), count.and_then(|count| u64::try_from(count).ok()))
    });
    let counted = running.chain(reserved).map(|(name, count)| {
        let (name, count) = name.zip(count).ok_or_else(|| missing("an instance or reservation omitted its type or count".to_owned()))?;
        Ok::<_, ProviderError>((on_demand(quotas, name)?.quota_code() == quota.quota_code()).then_some((name, count)))
    });
    let counts = counted.filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?.into_iter().into_grouping_map().sum();
    let names = counts.keys().map(|&name| InstanceType::from(name)).collect::<Vec<_>>();
    let types = future::join_all(names.chunks(100).map(async |batch| {
        let types = client.describe_instance_types().set_instance_types(Some(batch.to_vec())).include_unsupported_in_region(true).send().await;
        types.map(|answer| answer.instance_types.unwrap_or_default()).map_err(read_error("read instance types for quota usage"))
    }))
    .await
    .into_iter()
    .collect::<Result<Vec<_>, _>>()?;
    let vcpus = types.iter().flatten().filter_map(|kind| Some((kind.instance_type()?.as_str(), u64::try_from(kind.v_cpu_info()?.default_v_cpus()?).ok()?))).collect::<BTreeMap<_, _>>();
    counts.into_iter().try_fold(0_u64, |total, (name, count)| {
        let used = vcpus.get(name).and_then(|vcpus| vcpus.checked_mul(count)).and_then(|used| used.checked_add(total));
        used.ok_or_else(|| missing(format!("{name} omitted its vCPU count or exceeds the representable quota")))
    })
}

fn on_demand<'quotas>(quotas: &'quotas [ServiceQuota], instance_type: &str) -> Result<&'quotas ServiceQuota, ProviderError> {
    let family = match instance_type.split(|letter: char| !letter.is_ascii_alphabetic()).next().unwrap_or_default() {
        "u" => "high",
        family => family,
    };
    let matched = |quota: &ServiceQuota| {
        let families = quota.quota_name()?.strip_prefix("Running On-Demand ")?.strip_suffix(" instances")?.to_ascii_lowercase();
        families.split(|letter: char| !letter.is_ascii_alphabetic()).filter(|prefix| !prefix.is_empty() && family.starts_with(prefix)).map(str::len).max()
    };
    quotas
        .iter()
        .filter_map(|quota| Some((matched(quota)?, quota)))
        .max_by_key(|(length, _)| *length)
        .map(|(_, quota)| quota)
        .ok_or_else(|| ProviderError::sdk(Provider::Aws, "identify the EC2 On-Demand quota")(format!("no quota names the family of {instance_type}")))
}
