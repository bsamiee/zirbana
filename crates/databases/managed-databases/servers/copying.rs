use core::fmt;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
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
    #[schemars(with = "String")]
    pub minimum: SignedDuration = SignedDuration::ZERO,
    #[schemars(with = "String")]
    pub increment: SignedDuration = SignedDuration::from_secs(1),
}

impl fmt::Display for Billing {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { includes_creation, minimum, increment } = self;
        write!(formatter, "each started {increment:#} from {}", if *includes_creation { "its order" } else { "the time it runs" })?;
        if minimum > increment { write!(formatter, ", at least {minimum:#}") } else { Ok(()) }
    }
}
