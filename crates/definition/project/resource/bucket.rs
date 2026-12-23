use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::Name;
use crate::quantities::Days;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Object storage bucket with optional sharing, public reads, expiration, and object locks.")]
#[serde(default, deny_unknown_fields)]
#[schemars(rename = "Objects")]
pub struct Bucket {
    #[schemars(description = "Shared bucket name. Omit to create a bucket private to the app.")]
    #[schemars(with = "Name")]
    #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize", skip_serializing_if = "Option::is_none")]
    pub name: Option<Name> = None,
    #[schemars(description = "Allow unauthenticated object reads. Listing and writes still require credentials. Defaults to `false`.")]
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub public: bool = false,
    #[schemars(description = "Expire objects after this many whole days. Omit to keep objects until deleted.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expire: Option<Days> = None,
    #[schemars(description = "Prevent app credentials from deleting or replacing stored objects. Defaults to `false`.")]
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub lock: bool = false,
}
