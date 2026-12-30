use core::num::NonZero;

use crate::names::Key;
use crate::quantities::{Duration, Size};
use crate::reference::ResourceOptions;
use crate::resource::WEEK;
use crate::resource::message::Message;
use crate::schema::{Annotation, record};

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(description = "A stream with separate retained history and an optional transactional publishing database.")]
pub struct Stream {
    #[schemars(description = "Time to keep an entry, read or not. Defaults to 7 days.")]
    pub keep: Duration = WEEK,
    #[schemars(description = "Entries stored together in one partition. `keep` and `size` remove whole partitions. Defaults to 200,000.")]
    pub entries_per_partition: Option<NonZero<u32>> = None,
    #[schemars(description = "Maximum retained bytes. The stream removes its oldest partitions to meet this limit. Omit for no size limit.")]
    pub size: Option<Size> = None,
    #[schemars(description = "Type of each record's payload, which the generated connection of each app carries. Without one, a payload is any JSON value.")]
    pub message: Option<Message> = None,
    #[schemars(description = "The app's PostgreSQL request it publishes from. Omit to use the app's only PostgreSQL request.", transform = Annotation::Key("postgres"))]
    pub database: Option<Key> = None,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}
