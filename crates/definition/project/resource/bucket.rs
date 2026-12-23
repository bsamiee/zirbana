use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::Name;
use crate::quantities::Days;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A bucket an app requests by its name, or by how its objects are served and kept, each option set with the engine's admin \
    key and held by every form of object storage.")]
#[serde(default, deny_unknown_fields)]
#[schemars(rename = "Objects")]
pub struct Bucket {
    #[schemars(description = "Name of the bucket, under which the backend owns it.")]
    #[schemars(with = "Name")]
    #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize", skip_serializing_if = "Option::is_none")]
    pub name: Option<Name> = None,
    #[schemars(description = "Whether anyone reads each object without signing, a listing and every write staying signed: `false` unless stated.")]
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub public: bool = false,
    #[schemars(description = "Time in whole days after which an object expires: never unless stated.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expire: Option<Days> = None,
    #[schemars(description = "Whether no app key deletes, hides, or replaces what a key shows, from its first write until `expire` removes it: \
        `false` unless stated.")]
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub lock: bool = false,
}
