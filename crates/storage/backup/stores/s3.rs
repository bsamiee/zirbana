use core::num::NonZero;
use std::fs::File;

use async_trait::async_trait;
use aws_sdk_s3::types::{ObjectLockEventHold, ObjectLockLegalHoldStatus, ObjectLockRetentionMode};
use aws_sdk_s3::{operation::head_object::HeadObjectOutput, primitives::DateTime};
use aws_smithy_types_convert::date_time::DateTimeExt;
use futures::TryStreamExt;
use jiff::Timestamp;
use tokio_util::task::TaskTracker;
use zirbana_accounts::{Provider, ProviderError, Refusal, Scope, Supplier};
use zirbana_object_storage::transfers::{self, Condition, Properties, Uploaded};
use zirbana_object_storage::{ObjectStorage, buckets::Bucket};

use super::{Backend, Creation, Hold, Object, ObjectLock, ObjectVersion, Removal, Store, UnfinishedUploads, Upload, Versions};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct S3 {
    storage: ObjectStorage,
    bucket: String,
}

impl Store {
    #[must_use]
    pub fn s3(storage: ObjectStorage, bucket: String) -> Self { Self::new(S3 { storage, bucket }) }
}

impl S3 {
    fn object_version(&self, prefix: &str, key: Option<String>, version: Option<String>, modified: Option<DateTime>) -> Result<ObjectVersion, ProviderError> {
        let received = modified.and_then(|modified| modified.to_jiff().ok());
        key.zip(received).map(|(key, received)| ObjectVersion { key, version, received }).ok_or_else(|| ProviderError::incomplete(self.provider(), prefix))
    }
}

#[async_trait]
impl Backend for S3 {
    fn provider(&self) -> Provider { self.storage.provider() }

    fn object_lock(&self) -> Option<&dyn ObjectLock> { Some(self) }

    fn unfinished_uploads(&self) -> Option<&dyn UnfinishedUploads> { Some(self) }

    async fn list(&self, prefix: &str, versions: Versions) -> Result<Vec<ObjectVersion>, ProviderError> {
        match versions {
            Versions::All if Supplier::<Bucket>::capabilities(&self.storage).keeps_versions() => {
                let objects = self.storage.list_object_versions(&self.bucket, prefix).try_filter_map(async |entry| Ok(entry.left()));
                let versions = objects.and_then(async |object| {
                    let version = object.version_id.filter(|id| !id.is_empty()).ok_or_else(|| ProviderError::incomplete(self.provider(), prefix))?;
                    self.object_version(prefix, object.key, Some(version), object.last_modified)
                });
                versions.try_collect().await
            }
            Versions::All | Versions::Current => {
                let objects = self.storage.list_objects(&self.bucket, prefix);
                objects.and_then(async |object| self.object_version(prefix, object.key, None, object.last_modified)).try_collect().await
            }
        }
    }

    async fn find(&self, key: &str, version: Option<&str>) -> Result<Option<Object>, ProviderError> {
        self.storage
            .head_object(&self.bucket, key, version)
            .await?
            .map(|HeadObjectOutput { version_id, content_length, metadata, object_lock_legal_hold_status, object_lock_event_hold, object_lock_retain_until_date, .. }| {
                let bytes = content_length.and_then(|length| u64::try_from(length).ok()).ok_or_else(|| ProviderError::incomplete(self.provider(), key))?;
                let hold = match (object_lock_legal_hold_status, object_lock_event_hold) {
                    (Some(ObjectLockLegalHoldStatus::On), _) | (_, Some(ObjectLockEventHold::On)) => Some(Hold::Indefinite),
                    _ => object_lock_retain_until_date.map(|until| until.to_jiff().map_or(Hold::Indefinite, Hold::Until)),
                };
                Ok(Object { version: version_id, bytes, metadata: metadata.unwrap_or_default(), hold })
            })
            .transpose()
    }

    async fn create(&self, key: &str, Upload { file, content_type, metadata, retain_until }: Upload<'_>, _: &TaskTracker) -> Result<Creation, ProviderError> {
        let lock = retain_until.map(|until| (ObjectLockRetentionMode::Compliance, DateTime::from_jiff(until)));
        let properties = Properties { content_type: Some(content_type.to_owned()), metadata: metadata.into_iter().collect(), ..Properties::default() };
        let uploaded = self.storage.upload(&self.bucket, key, file, transfers::Upload { properties, condition: Condition::Absent, lock, ..transfers::Upload::default() }).await?;
        Ok(match uploaded {
            Uploaded::Stored { version } => Creation::Stored { version },
            Uploaded::PreconditionFailed => Creation::Exists,
        })
    }

    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError> {
        self.storage.download(&self.bucket, key, version, file).await.map(|written| written.is_some())
    }

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<Removal, ProviderError> { self.storage.delete_object(&self.bucket, key, version).await.map(|()| Removal::Deleted) }

    async fn finished(&self) { drop(self.storage.finished().await); }
}

#[async_trait]
impl ObjectLock for S3 {
    async fn is_enabled(&self) -> Result<bool, ProviderError> { self.storage.has_object_lock(&self.bucket).await }

    async fn retain_until(&self, key: &str, version: Option<&str>, until: Timestamp) -> Result<(), ProviderError> {
        let version = version.filter(|value| !matches!(*value, "" | "null")).ok_or_else(|| self.provider().refuse(key, Refusal::Unsupported("its bucket keeps no versions to lock")))?;
        self.storage.retain_until(&self.bucket, key, version, DateTime::from_jiff(until), &ObjectLockRetentionMode::Compliance).await
    }
}

#[async_trait]
impl UnfinishedUploads for S3 {
    async fn discard(&self, prefix: &str, select: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync), concurrency: NonZero<usize>) -> Result<Vec<(String, ProviderError)>, ProviderError> {
        let is_selected = |key: &str, received: DateTime| received.to_jiff().is_ok_and(|received| select(key, received));
        let failures = self.storage.abort_uploads(&self.bucket, prefix, is_selected, concurrency).await?;
        let failures = failures.into_iter().map(|(upload, failure)| match upload.key {
            Some(key) => Ok((key, failure)),
            None => Err(failure),
        });
        failures.collect()
    }
}
