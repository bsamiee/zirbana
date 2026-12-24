use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{CapacityReservationInstancePlatform, CapacityReservationState, CapacityReservationTenancy, CapacityReservationType, Filter, InstanceMatchCriteria};
use jiff::Timestamp;
use zirbana_accounts::aws::{Account, read_error};
use zirbana_accounts::{ProviderError, Scope};

use super::Reservation;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn read(account: &Account, size: &str, observed: Timestamp) -> Result<Vec<Reservation>, ProviderError> {
    let selected = account.location().zone.as_deref();
    let rows = Client::new(account.config())
        .describe_capacity_reservations()
        .filters(Filter::builder().name("state").values(CapacityReservationState::Active.as_str()).build())
        .filters(Filter::builder().name("instance-type").values(size).build())
        .into_paginator()
        .items()
        .send()
        .try_collect()
        .await
        .map_err(read_error("observe available EC2 capacity reservation slots"))?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let zone = row.availability_zone_id().or_else(|| row.availability_zone())?;
            let applicable = row.state() == Some(&CapacityReservationState::Active)
                && matches!(row.reservation_type(), None | Some(CapacityReservationType::Default))
                && row.interruptible() != Some(true)
                && row.instance_platform() == Some(&CapacityReservationInstancePlatform::LinuxUnix)
                && row.tenancy() == Some(&CapacityReservationTenancy::Default)
                && row.instance_match_criteria() == Some(&InstanceMatchCriteria::Open)
                && row.placement_group_arn().is_none()
                && row.outpost_arn().is_none()
                && selected.is_none_or(|wanted| row.availability_zone() == Some(wanted) || row.availability_zone_id() == Some(wanted))
                && row.instance_type() == Some(size);
            applicable.then_some(())?;
            Some(Reservation {
                id: row.capacity_reservation_id()?.to_owned(),
                account: row.owner_id()?.to_owned(),
                zone: zone.to_owned(),
                available: row.available_instance_count()?.try_into().ok()?,
                observed,
            })
        })
        .collect())
}
