//! The deadline of an expiring container where `tend` runs: the record its deadline file holds, and its renewal by the bytes the container
//! received (decisions 226 to 228).

use bollard_stubs::models::{ContainerStatsResponse, ContainerSummary};
use jiff::{Span, Timestamp};
use zirbana_types::{Duration, Refusal};

use crate::docker::TIME;

/// The deadline file of an expiring container: its deadline, and the bytes it had received when a sweep last wrote it (decision 226).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Record {
    pub deadline: Timestamp,
    pub received: u64,
}

/// What fails a renewal: a `zirbana.time` label that states no time above zero, or jiff's refusal of that label's text or of the deadline it gives.
#[derive(Debug, thiserror::Error)]
pub enum RenewalError {
    #[error(transparent)]
    Time(#[from] Refusal),
    #[error(transparent)]
    Jiff(#[from] jiff::Error),
}

/// The record a sweep writes for an expiring container that traffic renews, or none where it writes nothing (decision 228).
///
/// It reads the container's deadline file where one is held, the `deadline` of its label, the time of its `zirbana.time` label, and a one-shot
/// `stats`. With no file it records that deadline and the bytes received, summed over the container's networks. With a file it records the file's
/// deadline beside a count below the file's, a new baseline, and past 16 KiB above the file's count renews it to now plus the stated time, where
/// that moves it later by more than 5% of the time (decision 227), and writes nothing otherwise. A move in whole nanoseconds exceeds 5% of the
/// time exactly when it exceeds the time divided by 20 and rounded down.
/// A container with no time label, with no network in its `stats`, or with a network whose received bytes the sample lacks is never renewed by
/// traffic and records nothing, since a partial sample would set a false baseline.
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
