use core::num::NonZero;
use core::time::Duration;

use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};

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
        let cap = self.cap.get().as_micros();
        let scale = 1_u128 << (attempt.get() - 1).min(u64::BITS - 1);
        let ceiling = self.initial.get().as_micros().saturating_mul(scale).min(cap);
        let chosen = if self.jitter {
            let seed = Md5::new().chain_update(job).chain_update(attempt.get().to_be_bytes());
            let fraction = u128::from_be_bytes(seed.finalize().into()) >> u64::BITS;
            let half = ceiling.midpoint(0);
            (half + ((fraction * (ceiling - half)) >> u64::BITS)).max(1)
        } else {
            ceiling
        };
        Duration::from_micros(u64::try_from(chosen).unwrap_or(u64::MAX))
    }
}
