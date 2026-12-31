use core::num::NonZero;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "aws.Throughput", description = "Throughput mode of a shared filesystem.")]
pub enum Throughput {
    #[schemars(description = "Follow the load, and pay for each byte read or written.")]
    Elastic,
    #[schemars(description = "Follow the amount of stored data, with credits for bursts.")]
    Bursting,
    #[schemars(description = "Hold a fixed throughput in MiB per second.")]
    Provisioned(NonZero<u32>),
}

impl Throughput {
    pub const fn provisioned(self) -> Option<NonZero<u32>> {
        match self {
            Self::Provisioned(rate) => Some(rate),
            Self::Bursting | Self::Elastic => None,
        }
    }
}
