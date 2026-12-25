use core::num::NonZero;
use std::fs::File;

use async_trait::async_trait;
use aws_sdk_s3::operation::head_object::HeadObjectOutput;
use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::{ObjectIdentifier, ObjectLockLegalHoldStatus, ObjectLockRetentionMode};
use aws_smithy_types_convert::date_time::DateTimeExt;
use futures::TryStreamExt;
use jiff::Timestamp;
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_object_storage::ObjectStorage;
use zirbana_object_storage::transfers::{Upload, Uploaded};

use super::{Contents, Hold, Object, Store};

// --- [VALUES] --------------------------------------------------------------------------

const CONCURRENT_UPLOADS: NonZero<usize> = NonZero::new(8).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct S3 {
    pub storage: ObjectStorage,
    pub bucket: String,
}

#[async_trait]
impl Store for S3 {
    async fn list(&self, prefix: &str) -> Result<Vec<String>, ProviderError> { self.storage.list_objects(&self.bucket, prefix).try_filter_map(async |object| Ok(object.key)).try_collect().await }

    async fn find(&self, key: &str) -> Result<Option<Object>, ProviderError> {
        let found = self.storage.head_object(&self.bucket, key).await?;
        let read = found.map(|HeadObjectOutput { version_id, content_length, content_type, metadata, object_lock_legal_hold_status, object_lock_retain_until_date, .. }| {
            let bytes = content_length.and_then(|length| u64::try_from(length).ok()).ok_or_else(|| ProviderError::incomplete(self.storage.provider(), key))?;
            let hold = match object_lock_legal_hold_status {
                Some(ObjectLockLegalHoldStatus::On) => Some(Hold::Indefinite),
                _ => object_lock_retain_until_date.map(|until| until.to_jiff().map_or(Hold::Indefinite, Hold::Until)),
            };
            Ok(Object { key: key.to_owned(), version: version_id, bytes, content_type, metadata: metadata.unwrap_or_default(), hold })
        });
        read.transpose()
    }

    async fn create(&self, key: &str, Contents { file, content_type, metadata, retain_until }: Contents<'_>) -> Result<Uploaded, ProviderError> {
        let lock = retain_until.map(|until| (ObjectLockRetentionMode::Governance, DateTime::from_jiff(until)));
        self.storage.upload(&self.bucket, key, file, Upload { content_type, metadata, create_only: true, lock }).await
    }

    async fn retain_until(&self, Object { key, version, .. }: &Object, until: Timestamp) -> Result<(), ProviderError> {
        let version = version.as_deref().ok_or_else(|| self.storage.provider().refuse(key, Refusal::Unsupported("its bucket keeps no versions to lock")))?;
        self.storage.retain_until(&self.bucket, key, version, DateTime::from_jiff(until), &ObjectLockRetentionMode::Governance).await
    }

    async fn download(&self, key: &str, file: File) -> Result<bool, ProviderError> { self.storage.download(&self.bucket, key, file).await.map(|written| written.is_some()) }

    async fn discard_unfinished(&self, prefix: &str, select: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync)) -> Result<(), ProviderError> {
        let is_selected = |key: &str, received: DateTime| received.to_jiff().is_ok_and(|received| select(key, received));
        let failed = self.storage.abort_uploads(&self.bucket, prefix, is_selected, CONCURRENT_UPLOADS).await?;
        failed.into_iter().next().map_or(Ok(()), |(_, error)| Err(error))
    }

    async fn remove(&self, objects: &[Object], concurrency: NonZero<usize>) -> Result<(), ProviderError> {
        let versions = objects.iter().map(|Object { key, version, .. }| ObjectIdentifier::builder().key(key).set_version_id(version.clone()).build());
        let versions = versions.collect::<Result<Vec<_>, _>>().map_err(ProviderError::sdk(self.storage.provider(), "name the archives to delete"))?;
        self.storage.delete_objects(&self.bucket, &versions, concurrency).await.into_iter().next().map_or(Ok(()), |(_, error)| Err(error))
    }
}
