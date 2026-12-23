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
    #[schemars(description = "Retention for unread entries. Defaults to 7 days.")]
    #[serde(skip_serializing_if = "is_default_retention")]
    pub retention: Duration = RETENTION,
    #[schemars(description = "Entries per partition. Retention removes whole partitions. Defaults to 200,000.")]
    #[schemars(with = "NonZero<u32>")]
    #[serde(deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize", skip_serializing_if = "Option::is_none")]
    pub partition: Option<NonZero<u32>> = None,
    #[schemars(description = "Maximum retained bytes. The stream removes its oldest partitions to meet this limit. Omit for no size limit.")]
    #[schemars(with = "Size")]
    #[serde(deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize", skip_serializing_if = "Option::is_none")]
    pub size: Option<Size> = None,
    #[schemars(description = "PostgreSQL request for transactional publishing through its outbox. Omit to use the app's sole PostgreSQL request when one exists.")]
    #[schemars(with = "Key", transform = database_reference())]
    #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize", skip_serializing_if = "Option::is_none")]
    pub from: Option<Key> = None,
}
