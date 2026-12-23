use core::num::NonZero;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::Key;
use crate::quantities::{Duration, Size};
use crate::resource::{RETENTION, database_reference, is_default_retention};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A stream with separate retained history and an optional transactional publishing database.")]
#[serde(default, deny_unknown_fields)]
pub struct Stream {
    #[schemars(description = "How long an entry no group read is kept: 7 days unless stated.")]
    #[serde(skip_serializing_if = "is_default_retention")]
    pub retention: Duration = RETENTION,
    #[schemars(description = "Entries of one partition, which retention drops whole: 200,000 unless stated.")]
    #[schemars(with = "NonZero<u32>")]
    #[serde(deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize", skip_serializing_if = "Option::is_none")]
    pub partition: Option<NonZero<u32>> = None,
    #[schemars(description = "Bytes the stream keeps, past which its oldest partitions are dropped whole: no limit unless stated.")]
    #[schemars(with = "Size")]
    #[serde(deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize", skip_serializing_if = "Option::is_none")]
    pub size: Option<Size> = None,
    #[schemars(description = "The app's PostgreSQL request that publishes through its outbox. The sole PostgreSQL request is used when omitted.")]
    #[schemars(with = "Key", transform = database_reference())]
    #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize", skip_serializing_if = "Option::is_none")]
    pub from: Option<Key> = None,
}
