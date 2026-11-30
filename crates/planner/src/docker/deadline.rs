use core::hash::BuildHasher;
use std::collections::HashMap;

use bollard_stubs::models::{ContainerStatsResponse, ContainerSummary};
use jiff::Timestamp;
use zirbana_document::Duration;

use crate::PlannerError;
use crate::docker::{Label, labelled};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Record {
    pub deadline: Timestamp,
    pub received: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn due<S>(record: Option<&Record>, labels: Option<&HashMap<String, String, S>>) -> Option<Timestamp>
where S: BuildHasher {
    match (record.map(|held| held.deadline), labelled(labels, Label::Deadline).map(str::parse::<Timestamp>)) {
        (Some(deadline), _) | (None, Some(Ok(deadline))) => Some(deadline),
        (None, Some(Err(jiff::Error { .. })) | None) => None,
    }
}

pub fn timed<S>(labels: Option<&HashMap<String, String, S>>) -> Result<Option<Duration>, PlannerError>
where S: BuildHasher {
    let time = labelled(labels, Label::Time).map(str::parse::<Duration>);
    time.transpose().map_err(|refusal| PlannerError::Time(Box::new(refusal)))
}

pub fn renewal(record: Option<&Record>, container: &ContainerSummary, stats: &ContainerStatsResponse, now: Timestamp) -> Result<Option<Record>, PlannerError> {
    const TRAFFIC: u64 = 16 * bytesize::KIB;
    const SHARE: i32 = 20;
    let labels = container.labels.as_ref();
    let received = stats.networks.iter().flatten().map(|(_, network)| network.rx_bytes).reduce(|sum, bytes| Some(sum?.saturating_add(bytes?))).flatten();
    let (Some(time), Some(received)) = (timed(labels)?, received) else { return Ok(None) };
    match record {
        None => Ok(due(None, labels).map(|deadline| Record { deadline, received })),
        Some(held) if received < held.received => Ok(Some(Record { deadline: held.deadline, received })),
        Some(held) if received - held.received <= TRAFFIC => Ok(None),
        Some(held) => {
            let later = now.checked_add(*time.as_ref())?;
            Ok((later.duration_since(held.deadline) > *time.as_ref() / SHARE).then_some(Record { deadline: later, received }))
        }
    }
}
