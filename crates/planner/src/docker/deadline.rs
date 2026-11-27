use bollard_stubs::models::{ContainerStatsResponse, ContainerSummary};
use jiff::Timestamp;
use zirbana_types::Duration;

use crate::PlanError;
use crate::docker::Label;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Record {
    pub deadline: Timestamp,
    pub received: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn renewal(record: Option<&Record>, container: &ContainerSummary, stats: &ContainerStatsResponse, now: Timestamp) -> Result<Option<Record>, PlanError> {
    const TRAFFIC: u64 = 16 * 1024;
    const SHARE: i32 = 20;
    let label = |key: Label| container.labels.as_ref()?.get(&key.to_string()).map(String::as_str);
    let time = label(Label::Time).map(str::parse::<Duration>).transpose().map_err(PlanError::Time)?;
    let received = stats.networks.iter().flatten().map(|(_, network)| network.rx_bytes).reduce(|sum, bytes| Some(sum?.saturating_add(bytes?))).flatten();
    let (Some(time), Some(received)) = (time, received) else { return Ok(None) };
    match record {
        None => match label(Label::Deadline).map(str::parse::<Timestamp>) {
            Some(Ok(deadline)) => Ok(Some(Record { deadline, received })),
            Some(Err(jiff::Error { .. })) | None => Ok(None),
        },
        Some(held) if received < held.received => Ok(Some(Record { deadline: held.deadline, received })),
        Some(held) if received - held.received <= TRAFFIC => Ok(None),
        Some(held) => {
            let later = now.checked_add(*time.as_ref())?;
            Ok((later.duration_since(held.deadline) > *time.as_ref() / SHARE).then_some(Record { deadline: later, received }))
        }
    }
}
