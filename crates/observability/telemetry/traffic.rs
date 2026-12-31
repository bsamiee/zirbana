use core::{fmt, ops::Add};

use serde::{Deserialize, Serialize};

use crate::Histogram;

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "RequestOutcomes"))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcomes {
    pub succeeded: u64 = 0,
    pub failed: u64 = 0,
    pub unknown: u64 = 0,
}

impl Outcomes {
    pub const fn total(self) -> u64 { self.succeeded.saturating_add(self.failed).saturating_add(self.unknown) }

    pub fn known(self) -> Option<Self> { (self.unknown == 0).then_some(self) }

    #[expect(clippy::cast_precision_loss, reason = "Error rates are fractions of request counts")]
    pub fn error_rate(self) -> f64 { self.failed as f64 / self.succeeded.saturating_add(self.failed).max(1) as f64 }
}

impl Add for Outcomes {
    type Output = Self;

    fn add(self, Self { succeeded, failed, unknown }: Self) -> Self {
        Self { succeeded: self.succeeded.saturating_add(succeeded), failed: self.failed.saturating_add(failed), unknown: self.unknown.saturating_add(unknown) }
    }
}

impl fmt::Display for Outcomes {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} of {} requests failed", self.failed, self.total())?;
        self.known().map_or_else(|| write!(out, ", {} unknown", self.unknown), |_| Ok(()))
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Traffic {
    pub outcomes: Outcomes,
    pub latencies: Histogram,
}

impl Add for Traffic {
    type Output = Self;

    fn add(self, other: Self) -> Self { Self { outcomes: self.outcomes + other.outcomes, latencies: self.latencies + other.latencies } }
}
