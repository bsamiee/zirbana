use core::fmt::Debug;
use core::num::NonZero;
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;

use async_trait::async_trait;
use jiff::Timestamp;
use serde::Serialize;
use zirbana_accounts::ProviderError;
use zirbana_object_storage::transfers::Uploaded;

// --- [MODULES] -------------------------------------------------------------------------

mod objects;
mod s3;

pub use objects::Objects;
pub use s3::S3;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Hold {
    Until(Timestamp),
    Indefinite,
}

impl Hold {
    #[must_use]
    pub fn is_active(self, now: Timestamp) -> bool { self > Self::Until(now) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Object {
    pub version: Option<String>,
    pub bytes: u64,
    pub content_type: Option<String>,
    pub metadata: HashMap<String, String>,
    pub hold: Option<Hold>,
}

#[derive(Debug, Clone, Copy)]
pub struct Contents<'archive> {
    pub file: &'archive Path,
    pub content_type: &'archive str,
    pub metadata: &'archive [(&'archive str, String)],
    pub retain_until: Option<Timestamp>,
}

#[async_trait]
pub trait Store: Debug + Send + Sync {
    async fn list(&self, prefix: &str) -> Result<Vec<(String, Timestamp)>, ProviderError>;

    async fn find(&self, key: &str) -> Result<Option<Object>, ProviderError>;

    async fn create(&self, key: &str, contents: Contents<'_>) -> Result<Uploaded, ProviderError>;

    async fn retain_until(&self, key: &str, version: Option<&str>, until: Timestamp) -> Result<(), ProviderError>;

    async fn download(&self, key: &str, bytes: u64, file: File) -> Result<bool, ProviderError>;

    async fn discard_unfinished(
        &self,
        prefix: &str,
        select: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync),
        concurrency: NonZero<usize>,
    ) -> Result<Vec<(String, ProviderError)>, ProviderError>;

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError>;
}
