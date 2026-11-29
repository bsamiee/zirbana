use core::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Part, builder};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::VariantArray, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum Category {
    RelationalDatabase,
    ObjectStorage,
    Cache,
    KeyValue,
    Queue,
    Stream,
    Identity,
    Mail,
    ReverseProxy,
}

impl From<Part> for Category {
    fn from(value: Part) -> Self {
        match value {
            Part::Postgres => Self::RelationalDatabase,
            Part::Bucket => Self::ObjectStorage,
            Part::Cache => Self::Cache,
            Part::Kv => Self::KeyValue,
            Part::Stream => Self::Stream,
            Part::Identity => Self::Identity,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum Slot {
    SecretStore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, strum::VariantArray)]
#[schemars(description = "A vendor's form a category or a slot of the backend takes, its tag alone, since the engine names each bucket and the \
    Doppler project of a form after the backend.")]
pub enum Form {
    #[schemars(description = "Cloudflare R2, for object storage.", transform = builder(&[]))]
    #[serde(rename = "cloudflare.r2")]
    CloudflareR2,
    #[schemars(
        description = "A Doppler project named for the backend, for the secret store, whose config each environment's name names.",
        transform = builder(&[])
    )]
    #[serde(rename = "doppler.project")]
    DopplerProject,
}

impl fmt::Display for Form {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { self.serialize(f) }
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Served {
    #[display("{_0}")]
    Category(Category),
    #[display("{_0}")]
    Slot(Slot),
}
