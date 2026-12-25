use core::fmt::Debug;
use core::num::NonZero;
use std::fs::File;
use std::path::Path;

use async_trait::async_trait;
use jiff::Timestamp;
use zirbana_accounts::ProviderError;
use zirbana_object_storage::objects::ObjectVersion;
use zirbana_object_storage::transfers::DownloadedObject;

// --- [MODULES] -------------------------------------------------------------------------

mod objects;
mod s3;

pub use objects::Objects;
pub use s3::S3;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Object {
    pub key: String,
    pub stored: Timestamp,
    pub bytes: u64,
    pub version: Option<String>,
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
    async fn list(&self, prefix: &str) -> Result<Vec<Object>, ProviderError>;

    async fn find(&self, key: &str) -> Result<Option<(Object, DownloadedObject)>, ProviderError>;

    async fn create(&self, key: &str, contents: Contents<'_>) -> Result<(), ProviderError>;

    async fn retain_until(&self, object: &ObjectVersion, until: Timestamp) -> Result<(), ProviderError>;

    async fn download(&self, key: &str, file: File) -> Result<Option<DownloadedObject>, ProviderError>;

    async fn discard_unfinished(&self, prefix: &str, select: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync)) -> Result<(), ProviderError>;

    async fn remove(&self, objects: &[ObjectVersion], concurrency: NonZero<usize>) -> Result<(), ProviderError>;
}
