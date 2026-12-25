use core::num::NonZero;
use std::fs::File;

use async_trait::async_trait;
use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::{MultipartUpload, ObjectLockRetentionMode};
use jiff::Timestamp;
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_object_storage::ObjectStorage;
use zirbana_object_storage::objects::ObjectVersion;
use zirbana_object_storage::transfers::{DownloadedObject, Upload};

use super::{Contents, Object, Store};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct S3 {
    pub storage: ObjectStorage,
    pub bucket: String,
}

impl S3 {
    fn object(&self, key: &str, modified: Option<&DateTime>, length: Option<i64>, version: Option<String>) -> Result<Object, ProviderError> {
        let read = modified.and_then(timestamp).zip(length.and_then(|length| u64::try_from(length).ok()));
        read.map(|(stored, bytes)| Object { key: key.to_owned(), stored, bytes, version }).ok_or_else(|| ProviderError::incomplete(self.storage.provider(), key))
    }
}

#[async_trait]
impl Store for S3 {
    async fn list(&self, prefix: &str) -> Result<Vec<Object>, ProviderError> {
        let listed = self.storage.list_objects(&self.bucket, prefix).await?;
        listed.iter().filter_map(|object| Some(self.object(object.key()?, object.last_modified(), object.size(), None))).collect()
    }

    async fn find(&self, key: &str) -> Result<Option<(Object, DownloadedObject)>, ProviderError> {
        let Some(found) = self.storage.head_object(&self.bucket, key).await? else { return Ok(None) };
        let object = self.object(key, found.last_modified.as_ref(), found.content_length, found.version_id)?;
        Ok(Some((object, DownloadedObject { content_type: found.content_type, metadata: found.metadata.unwrap_or_default() })))
    }

    async fn create(&self, key: &str, Contents { file, content_type, metadata, retain_until }: Contents<'_>) -> Result<(), ProviderError> {
        let retain_until = retain_until.map(date);
        self.storage.upload(&self.bucket, key, file, Upload { content_type, metadata, create_only: true, retain_until }).await
    }

    async fn retain_until(&self, ObjectVersion { key, version }: &ObjectVersion, until: Timestamp) -> Result<(), ProviderError> {
        let version = version.as_deref().ok_or_else(|| self.storage.provider().refuse(key, Refusal::Unsupported("its bucket keeps no versions to lock")))?;
        self.storage.retain_until(&self.bucket, key, version, date(until), &ObjectLockRetentionMode::Governance).await
    }

    async fn download(&self, key: &str, file: File) -> Result<Option<DownloadedObject>, ProviderError> { self.storage.download(&self.bucket, key, file).await }

    async fn discard_unfinished(&self, prefix: &str, select: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync)) -> Result<(), ProviderError> {
        let is_selected = |upload: &MultipartUpload| upload.key().zip(upload.initiated().and_then(timestamp)).is_some_and(|(key, started)| select(key, started));
        self.storage.abort_uploads(&self.bucket, prefix, is_selected).await
    }

    async fn remove(&self, objects: &[ObjectVersion], concurrency: NonZero<usize>) -> Result<(), ProviderError> {
        self.storage.delete_objects(&self.bucket, objects, concurrency).await.into_iter().next().map_or(Ok(()), Err)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn timestamp(date: &DateTime) -> Option<Timestamp> { Timestamp::new(date.secs(), date.subsec_nanos().cast_signed()).ok() }

fn date(at: Timestamp) -> DateTime { DateTime::from_nanos(at.as_nanosecond()).unwrap_or_else(|_| DateTime::from_secs(at.as_second())) }
