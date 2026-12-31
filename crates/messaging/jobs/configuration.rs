use core::{cmp::Ordering, num::NonZero, time::Duration};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::value::to_raw_value;

use crate::errors::JobsError;
use crate::job::{DeadLetterCause, Lease};
use crate::message::MessageSchema;
use crate::operation::truncate_interval;
use crate::schedule::{PositiveDuration, Schedule};
use crate::store::DeliveryChange;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkerConfig {
    pub message: Option<MessageSchema>,
    pub timeout: Option<PositiveDuration>,
    pub retry: RetryPolicy,
    pub version: Option<String>,
    pub origin: Option<WorkerOrigin>,
    pub replica: Option<String>,
    pub schedules: Vec<Schedule>,
    pub lease: PositiveDuration = const { PositiveDuration::new(Duration::from_secs(30)).unwrap() },
    pub poll_interval: PositiveDuration = const { PositiveDuration::new(Duration::from_secs(1)).unwrap() },
    pub grace_period: PositiveDuration = const { PositiveDuration::new(Duration::from_secs(8)).unwrap() },
}

impl WorkerConfig {
    pub(crate) fn retry_interval(&self) -> Duration { self.poll_interval.get().min(self.lease.get() / 4) }

    pub(crate) fn busy_interval(&self, refusals: u32) -> Duration { self.retry_interval().min(Duration::from_millis(5).saturating_mul(2_u32.saturating_pow(refusals))) }

    pub(crate) fn check_schedules(&self) -> Result<(), JobsError> {
        let (Some(message), Some(schedule)) = (&self.message, self.schedules.first()) else { return Ok(()) };
        message.check(&to_raw_value(&Timestamp::UNIX_EPOCH)?).map_err(|source| JobsError::RefusedSchedule { schedule: Box::new(schedule.clone()), source })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerOrigin {
    pub process: String,
    pub release: String,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct RetryPolicy {
    pub attempts: NonZero<u32> = const { NonZero::new(5).unwrap() },
    pub cap: PositiveDuration = const { PositiveDuration::new(Duration::from_mins(5)).unwrap() },
    pub initial: PositiveDuration = const { PositiveDuration::new(Duration::from_secs(1)).unwrap() },
    pub jitter: bool,
}

impl RetryPolicy {
    pub(crate) fn change(&self, lease: &Lease, delay: Option<Duration>, reason: Option<String>, exhausted: DeadLetterCause) -> DeliveryChange {
        match lease.attempt.cmp(&self.attempts) {
            Ordering::Less => DeliveryChange::Retry { delay: truncate_interval(delay.unwrap_or_else(|| self.backoff(lease))), reason },
            Ordering::Equal | Ordering::Greater => DeliveryChange::Dead { cause: exhausted, reason },
        }
    }

    fn backoff(&self, lease: &Lease) -> Duration {
        let doubled = self.initial.get().as_micros().saturating_mul(2_u128.saturating_pow(lease.attempt.get() - 1));
        let longest = doubled.min(self.cap.get().as_micros());
        let share = u128::from(self.jitter) * (lease.id.as_u128() % (1 << u32::BITS));
        let earlier = (longest / 2 * share) >> u32::BITS;
        Duration::from_micros(u64::try_from(longest - earlier).unwrap_or(u64::MAX))
    }
}
