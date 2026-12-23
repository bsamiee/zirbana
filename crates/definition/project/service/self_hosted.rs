use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "Member", description = "A member of the catalog that serves its category in place of the category's default.")]
#[serde(rename_all = "lowercase")]
pub enum SelfHosted {
    #[schemars(description = "Use Redis for cache and durable key-value storage.")]
    #[schemars(transform = Annotation::Builder { name: "redis", module: "zirbana", positional: vec![] })]
    Redis,
    #[schemars(description = "The member `rustfs`, for object storage.")]
    #[schemars(transform = Annotation::Builder { name: "rustfs", module: "zirbana", positional: vec![] })]
    Rustfs,
}
