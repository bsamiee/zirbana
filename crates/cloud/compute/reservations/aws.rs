use aws_sdk_ec2::types::{CapacityReservationInstancePlatform, CapacityReservationState, CapacityReservationTenancy, CapacityReservationType, Filter, InstanceMatchCriteria};
use jiff::Timestamp;
use zirbana_accounts::ProviderError;
use zirbana_accounts::aws::read_error;

use super::Reservation;
use crate::machines::aws::Machines;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn read(machines: &Machines, observed: Timestamp) -> Result<Vec<Reservation>, ProviderError> {
    let rows = machines
        .region
        .client
        .describe_capacity_reservations()
        .filters(Filter::builder().name("state").values(CapacityReservationState::Active.as_str()).build())
        .filters(Filter::builder().name("instance-type").values(&machines.instance_type).build())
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
                && machines.region.zone.as_deref().is_none_or(|wanted| row.availability_zone() == Some(wanted) || row.availability_zone_id() == Some(wanted))
                && row.instance_type() == Some(machines.instance_type.as_str());
            applicable
                .then(|| {
                    Some(Reservation {
                        id: row.capacity_reservation_id()?.to_owned(),
                        account: row.owner_id()?.to_owned(),
                        zone: zone.to_owned(),
                        available: row.available_instance_count()?.try_into().ok()?,
                        observed,
                    })
                })
                .flatten()
        })
        .collect())
}
