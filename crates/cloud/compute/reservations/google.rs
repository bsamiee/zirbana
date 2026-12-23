use std::collections::BTreeMap;

use futures::TryStreamExt;
use google_cloud_compute_v1::client::Reservations;
use google_cloud_compute_v1::model::machine_type::Accelerators;
use google_cloud_compute_v1::model::reservation;
use google_cloud_gax::paginator::ItemPaginator;
use jiff::Timestamp;
use zirbana_accounts::google::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::Reservation;
use crate::machines::google::Zone;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn read(client: &Client, zone: &Zone, machine_type: &str, expected_accelerators: &[Accelerators], observed: Timestamp) -> Result<Vec<Reservation>, ProviderError> {
    let Some(expected) = accelerator_counts(expected_accelerators.iter().map(|unit| (unit.guest_accelerator_type.as_deref(), unit.guest_accelerator_count))) else {
        return Ok(Vec::new());
    };
    let provider = Provider::Google;
    let reservations = client.open(async |credentials| Reservations::builder().with_credentials(credentials).build().await).await?;
    let rows = reservations
        .list()
        .set_project(&zone.project)
        .set_zone(&zone.name)
        .by_item()
        .into_stream()
        .try_collect::<Vec<_>>()
        .await
        .map_err(ProviderError::sdk(provider, "observe available Compute Engine reservation slots"))?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let matched_zone = row.zone.as_deref()?.rsplit('/').next()? == zone.name;
            let held = row.specific_reservation?;
            let configuration = held.instance_properties?;
            let applicable = row.status == Some(reservation::Status::Ready)
                && matched_zone
                && !row.specific_reservation_required.unwrap_or_default()
                && configuration.machine_type.as_deref() == Some(machine_type)
                && accelerator_counts(configuration.guest_accelerators.iter().map(|unit| (unit.accelerator_type.as_deref(), unit.accelerator_count))).as_ref() == Some(&expected)
                && configuration.local_ssds.is_empty()
                && configuration.min_cpu_platform.is_none()
                && row.resource_policies.is_empty()
                && matches!(row.confidential_compute_type, None | Some(reservation::ConfidentialComputeType::Unspecified));
            applicable
                .then(|| {
                    Some(Reservation {
                        id: row.name?,
                        account: zone.project.clone(),
                        zone: zone.name.clone(),
                        available: u32::try_from(held.assured_count?).ok()?.saturating_sub(u32::try_from(held.in_use_count?).ok()?),
                        observed,
                    })
                })
                .flatten()
        })
        .collect())
}

fn accelerator_counts<'spec>(items: impl IntoIterator<Item = (Option<&'spec str>, Option<i32>)>) -> Option<BTreeMap<&'spec str, u32>> {
    items.into_iter().try_fold(BTreeMap::<_, u32>::new(), |mut counts, (kind, count)| {
        let name = kind?.rsplit('/').next().filter(|name| !name.is_empty())?;
        let units = u32::try_from(count?).ok()?;
        if units > 0 {
            let total = counts.entry(name).or_default();
            *total = total.checked_add(units)?;
        }
        Some(counts)
    })
}
