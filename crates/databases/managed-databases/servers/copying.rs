use core::{fmt, num::NonZero, time::Duration};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    pub id: String,
    #[schemars(with = "Option<String>")]
    pub created_at: Option<Timestamp>,
    pub bytes: Option<u64>,
    pub ready: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Copying {
    pub method: CopyMethod,
    pub billing: Billing,
    #[schemars(with = "Option<String>")]
    pub lifetime: Option<SignedDuration> = None,
    #[schemars(with = "Option<String>")]
    pub recoverable: Option<SignedDuration> = None,
    pub nests: bool = true,
}

impl fmt::Display for Copying {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}, billed for {}", self.method, self.billing)?;
        self.recoverable.iter().try_for_each(|window| write!(formatter, ". Its supplier can bring it back for {window:#} after its removal"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum CopyMethod {
    #[display("a branch that shares the storage of its source")]
    Branch,
    #[display("a clone with a disk of its own, made in minutes at any size")]
    Clone,
    #[display("a restore that writes all data again")]
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Billing {
    pub includes_creation: bool = false,
    pub minimum_seconds: u64 = 0,
    pub increment_seconds: NonZero<u64> = NonZero::<u64>::MIN,
}

impl Billing {
    #[must_use]
    pub fn billed(&self, creation: Duration, service: Duration) -> Duration {
        let used = service + creation * u32::from(self.includes_creation);
        Duration::from_secs(used.as_secs().max(self.minimum_seconds).next_multiple_of(self.increment_seconds.get()))
    }
}

impl fmt::Display for Billing {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [minimum, increment] = [self.minimum_seconds, self.increment_seconds.get()].map(Duration::from_secs).map(|duration| SignedDuration::try_from(duration).unwrap_or(SignedDuration::MAX));
        write!(formatter, "each started {increment:#} from {}", if self.includes_creation { "its order" } else { "the time it runs" })?;
        if minimum > increment { write!(formatter, ", at least {minimum:#}") } else { Ok(()) }
    }
}
