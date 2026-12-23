use core::num::NonZero;
use core::time::Duration;

use md5::{Digest, Md5};
use serde::{Deserialize, Deserializer, Serialize};

use crate::duration::PositiveDuration;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct RetryPolicy {
    pub attempts: Attempts,
    pub cap: PositiveDuration,
    pub initial: PositiveDuration,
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

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            attempts: const { Attempts::new(5).unwrap() },
            cap: const { PositiveDuration::new(Duration::from_mins(5)).unwrap() },
            initial: const { PositiveDuration::new(Duration::from_secs(1)).unwrap() },
            jitter: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "bindings", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct Attempts(#[cfg_attr(feature = "bindings", schemars(range(min = 1, max = Attempts::MOST)))] u32);

impl Attempts {
    const MOST: u32 = i32::MAX.cast_unsigned() - 1;

    #[must_use]
    pub const fn new(count: u32) -> Option<Self> {
        match count {
            1..=Self::MOST => Some(Self(count)),
            _ => None,
        }
    }

    #[must_use]
    pub const fn get(self) -> u32 { self.0 }
}

impl<'de> Deserialize<'de> for Attempts {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        let count = u32::deserialize(deserializer)?;
        Self::new(count).ok_or_else(|| serde::de::Error::custom(format_args!("{count} attempts lie outside 1 to {}", Self::MOST)))
    }
}
