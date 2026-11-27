use bollard_stubs::models::{ContainerStatsResponse, ContainerSummary};
use jiff::{Span, Timestamp};
use zirbana_types::{Duration, Refusal};

use crate::docker::TIME;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Record {
    pub deadline: Timestamp,
    pub received: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum RenewalError {
    #[error(transparent)]
    Time(#[from] Refusal),
    #[error(transparent)]
    Jiff(#[from] jiff::Error),
}

pub fn renewal(record: Option<&Record>, deadline: Timestamp, container: &ContainerSummary, stats: &ContainerStatsResponse, now: Timestamp) -> Result<Option<Record>, RenewalError> {
    let time = container.labels.as_ref().and_then(|labels| labels.get(TIME));
    let networks = stats.networks.iter().flatten().map(|(_, network)| network.rx_bytes);
    let (Some(time), Some(Some(received))) = (time, networks.reduce(|sum, received| Some(sum?.saturating_add(received?)))) else { return Ok(None) };
    Ok(match record {
        None => Some(Record { deadline, received }),
        Some(held) if received < held.received => Some(Record { deadline: held.deadline, received }),
        Some(held) if received - held.received <= 16 * 1024 => None,
        Some(held) => {
            let time = Duration::try_from(time.parse::<Span>()?)?;
            let later = now.checked_add(*time.as_ref())?;
            (later.duration_since(held.deadline) > *time.as_ref() / 20).then_some(Record { deadline: later, received })
        }
    })
}
