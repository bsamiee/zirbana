use core::num::NonZero;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::Key;
use crate::quantities::{Duration, Size};
use crate::reference::ResourceOptions;
use crate::resource::{RETENTION, is_default_retention};
use crate::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A stream with separate retained history and an optional transactional publishing database.")]
#[serde(default, deny_unknown_fields)]
pub struct Stream {
    #[schemars(description = "Retention for unread entries. Defaults to 7 days.")]
    #[serde(skip_serializing_if = "is_default_retention")]
    pub retention: Duration = RETENTION,
    #[schemars(description = "Entries per partition. Retention removes whole partitions. Defaults to 200,000.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partition: Option<NonZero<u32>> = None,
    #[schemars(description = "Maximum retained bytes. The stream removes its oldest partitions to meet this limit. Omit for no size limit.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<Size> = None,
    #[schemars(description = "PostgreSQL request for transactional publishing through its outbox. Omit to use the app's sole PostgreSQL request when one exists.")]
    #[schemars(transform = Annotation::Key("postgres"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Key> = None,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}
