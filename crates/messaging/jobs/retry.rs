use core::num::NonZero;
use core::time::Duration;

use backon::{BackoffBuilder, ExponentialBuilder};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::duration::PositiveDuration;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct RetryPolicy {
    pub attempts: NonZero<u32> = const { NonZero::new(5).unwrap() },
    pub cap: PositiveDuration = const { PositiveDuration::new(Duration::from_mins(5)).unwrap() },
    pub initial: PositiveDuration = const { PositiveDuration::new(Duration::from_secs(1)).unwrap() },
    pub jitter: bool,
}

impl RetryPolicy {
    pub(crate) fn backoff(&self, job: &str, attempt: NonZero<u32>) -> Duration {
        let delays = ExponentialBuilder::new().with_min_delay(self.initial.get()).with_max_delay(self.cap.get()).without_max_times();
        let delays = if self.jitter { delays.with_jitter().with_jitter_seed(Uuid::from_bytes(Md5::digest(job).into()).as_u64_pair().0) } else { delays };
        delays.build().nth(usize::try_from(attempt.get() - 1).unwrap_or(usize::MAX)).unwrap_or(self.cap.get())
    }
}
