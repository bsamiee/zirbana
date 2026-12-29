use core::num::NonZero;
use std::{fs::File, sync::Arc};

use async_trait::async_trait;
use aws_sdk_s3::types::{ObjectLockEventHold, ObjectLockLegalHoldStatus, ObjectLockRetentionMode};
use aws_sdk_s3::{operation::head_object::HeadObjectOutput, primitives::DateTime};
use aws_smithy_types_convert::date_time::DateTimeExt;
use futures::TryStreamExt;
use jiff::Timestamp;
use zirbana_accounts::{Provider, ProviderError, Refusal, Scope, Supplier};
use zirbana_object_storage::transfers::{self, Uploaded};
use zirbana_object_storage::{ObjectStorage, buckets::Bucket};

use super::{Backend, Hold, Object, Store, Upload};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct S3 {
    storage: ObjectStorage,
    bucket: String,
}

impl Store {
    #[must_use]
    pub fn s3(storage: ObjectStorage, bucket: String) -> Self { Self(Arc::new(S3 { storage, bucket })) }
}

#[async_trait]
impl Backend for S3 {
    fn provider(&self) -> Provider { self.storage.provider() }

    async fn has_object_lock(&self) -> Result<bool, ProviderError> { self.storage.has_object_lock(&self.bucket).await }

    fn can_discard_unfinished(&self) -> bool { true }

    async fn list(&self, prefix: &str) -> Result<Vec<(String, Timestamp)>, ProviderError> {
        self.storage
            .list_objects(&self.bucket, prefix)
            .and_then(async |object| {
                let modified = object.last_modified.and_then(|modified| modified.to_jiff().ok());
                object.key.zip(modified).ok_or_else(|| ProviderError::incomplete(self.provider(), prefix))
            })
            .try_collect()
            .await
    }

    async fn versions(&self, prefix: &str) -> Result<Vec<(String, Option<String>)>, ProviderError> {
        if Supplier::<Bucket>::capabilities(&self.storage).keeps_versions() {
            self.storage
                .list_object_versions(&self.bucket, prefix)
                .try_filter_map(async |entry| {
                    entry
                        .left()
                        .map(|object| {
                            let key = object.key.ok_or_else(|| ProviderError::incomplete(self.provider(), prefix))?;
                            let version = object.version_id.filter(|id| !id.is_empty()).ok_or_else(|| ProviderError::incomplete(self.provider(), &key))?;
                            Ok((key, Some(version)))
                        })
                        .transpose()
                })
                .try_collect()
                .await
        } else {
            Ok(self.list(prefix).await?.into_iter().map(|(key, _)| (key, None)).collect())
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

    async fn create(&self, key: &str, Upload { file, content_type, metadata, retain_until }: Upload<'_>) -> Result<Uploaded, ProviderError> {
        let lock = retain_until.map(|until| (ObjectLockRetentionMode::Compliance, DateTime::from_jiff(until)));
        self.storage.upload(&self.bucket, key, file, transfers::Upload { content_type, metadata, create_only: true, lock }).await
    }

    async fn retain_until(&self, key: &str, version: Option<&str>, until: Timestamp) -> Result<(), ProviderError> {
        let version = version.filter(|value| !matches!(*value, "" | "null")).ok_or_else(|| self.provider().refuse(key, Refusal::Unsupported("its bucket keeps no versions to lock")))?;
        self.storage.retain_until(&self.bucket, key, version, DateTime::from_jiff(until), &ObjectLockRetentionMode::Compliance).await
    }

    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError> {
        self.storage.download(&self.bucket, key, version, file).await.map(|written| written.is_some())
    }

    async fn discard_unfinished(
        &self,
        prefix: &str,
        select: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync),
        concurrency: NonZero<usize>,
    ) -> Result<Vec<(String, ProviderError)>, ProviderError> {
        let is_selected = |key: &str, received: DateTime| received.to_jiff().is_ok_and(|received| select(key, received));
        let failures = self.storage.abort_uploads(&self.bucket, prefix, is_selected, concurrency).await?;
        failures
            .into_iter()
            .map(|(upload, error)| match upload.key {
                Some(key) => Ok((key, error)),
                None => Err(error),
            })
            .collect()
    }

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError> { self.storage.delete_object(&self.bucket, key, version).await }
}
