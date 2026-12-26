use core::{fmt::Debug, num::NonZero};
use std::{collections::HashMap, fs::File, path::Path};

use async_trait::async_trait;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Provider, ProviderError};
use zirbana_object_storage::transfers::Uploaded;

// --- [MODULES] -------------------------------------------------------------------------

mod object_store;
mod s3;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Store: Debug + Send + Sync {
    fn provider(&self) -> Provider;

    async fn has_object_lock(&self) -> Result<bool, ProviderError> { Ok(false) }

    fn can_discard_unfinished(&self) -> bool { false }

    async fn list(&self, prefix: &str) -> Result<Vec<(String, Timestamp)>, ProviderError>;

    async fn versions(&self, prefix: &str) -> Result<Vec<(String, Option<String>)>, ProviderError>;

    async fn find(&self, key: &str, version: Option<&str>) -> Result<Option<ObjectMetadata>, ProviderError>;

    async fn create(&self, key: &str, archive: ArchiveUpload<'_>) -> Result<Uploaded, ProviderError>;

    async fn retain_until(&self, key: &str, version: Option<&str>, until: Timestamp) -> Result<(), ProviderError>;

    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError>;

    async fn discard_unfinished(
        &self,
        prefix: &str,
        select: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync),
        concurrency: NonZero<usize>,
    ) -> Result<Vec<(String, ProviderError)>, ProviderError>;

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Hold {
    Until(#[schemars(with = "String")] Timestamp),
    Indefinite,
}

impl Hold {
    #[must_use]
    pub fn is_active(self, now: Timestamp) -> bool { self > Self::Until(now) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectMetadata {
    pub version: Option<String>,
    pub bytes: u64,
    pub content_type: Option<String>,
    pub metadata: HashMap<String, String>,
    pub hold: Option<Hold>,
}

#[derive(Debug, Clone, Copy)]
pub struct ArchiveUpload<'archive> {
    pub file: &'archive Path,
    pub content_type: &'archive str,
    pub metadata: &'archive [(&'archive str, String)],
    pub retain_until: Option<Timestamp>,
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use object_store::Objects;
pub use s3::S3;
