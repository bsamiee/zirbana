use core::num::NonZero;
use std::fs::File;

use async_trait::async_trait;
use aws_sdk_s3::types::{ObjectLockEventHold, ObjectLockLegalHoldStatus, ObjectLockRetentionMode};
use aws_sdk_s3::{operation::head_object::HeadObjectOutput, primitives::DateTime};
use aws_smithy_types_convert::date_time::DateTimeExt;
use futures::TryStreamExt;
use jiff::Timestamp;
use zirbana_accounts::{Provider, ProviderError, Refusal, Scope, Supplier};
use zirbana_object_storage::transfers::{self, Condition, Properties, Uploaded};
use zirbana_object_storage::{ObjectStorage, buckets::Bucket};

use super::{Backend, Hold, Object, ObjectVersion, RECORD, Store, Upload, Versions, occupied};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct S3 {
    storage: ObjectStorage,
    bucket: String,
}

impl S3 {
    fn object<'archive>(&'archive self, key: &'archive str, version: Option<&'archive str>) -> zirbana_object_storage::Object<'archive> {
        zirbana_object_storage::Object { version, ..self.storage.object(&self.bucket, key) }
    }
}

impl Store {
    pub fn s3(storage: ObjectStorage, bucket: String) -> Self { Self::new(S3 { storage, bucket }) }
}

#[async_trait]
impl Backend for S3 {
    fn provider(&self) -> Provider { self.storage.provider() }

    async fn list(&self, prefix: &str, versions: Versions) -> Result<Vec<ObjectVersion>, ProviderError> {
        match versions {
            Versions::All if Supplier::<Bucket>::capabilities(&self.storage).keeps_versions() => {
                let objects = self.storage.list_object_versions(&self.bucket, prefix).try_filter_map(async |entry| Ok(entry.left()));
                let versions = objects.and_then(async |object| {
                    let version = object.version_id.filter(|id| !id.is_empty()).ok_or_else(|| ProviderError::incomplete(self.provider(), prefix))?;
                    ObjectVersion::new(self.provider(), prefix, object.key, Some(version), object.last_modified.and_then(received))
                });
                versions.try_collect().await
            }
            Versions::All | Versions::Current => {
                let objects = self.storage.list_objects(&self.bucket, prefix);
                objects.and_then(async |object| ObjectVersion::new(self.provider(), prefix, object.key, None, object.last_modified.and_then(received))).try_collect().await
            }
        }
    }

    async fn find(&self, key: &str, version: Option<&str>) -> Result<Option<Object>, ProviderError> {
        self.object(key, version)
            .head()
            .await?
            .map(|HeadObjectOutput { version_id, content_length, metadata, object_lock_legal_hold_status, object_lock_event_hold, object_lock_retain_until_date, .. }| {
                let bytes = content_length.and_then(|length| u64::try_from(length).ok()).ok_or_else(|| ProviderError::incomplete(self.provider(), key))?;
                let hold = match (object_lock_legal_hold_status, object_lock_event_hold) {
                    (Some(ObjectLockLegalHoldStatus::On), _) | (_, Some(ObjectLockEventHold::On)) => Some(Hold::Indefinite),
                    _ => object_lock_retain_until_date.map(|until| until.to_jiff().map_or(Hold::Indefinite, Hold::Until)),
                };
                Ok(Object { version: version_id, bytes, record: metadata.and_then(|mut metadata| metadata.remove(RECORD)), hold })
            })
            .transpose()
    }

    async fn create(&self, key: &str, Upload { file, content_type, record, retain_until, .. }: Upload<'_>) -> Result<Option<String>, ProviderError> {
        let lock = retain_until.map(|until| (ObjectLockRetentionMode::Compliance, until));
        let properties = Properties { content_type: Some(content_type.to_owned()), metadata: record.map(|record| (RECORD.to_owned(), record)).into_iter().collect(), ..Properties::default() };
        let uploaded = self.object(key, None).upload(file, transfers::Upload { properties, condition: Condition::Absent, lock, ..transfers::Upload::default() }).await?;
        match uploaded {
            Uploaded::Stored { version } => Ok(version),
            Uploaded::PreconditionFailed => Err(occupied(self.provider())),
        }
    }

    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError> { self.object(key, version).download(file).await.map(|written| written.is_some()) }

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError> { self.object(key, version).delete().await }

    async fn has_object_lock(&self) -> Result<bool, ProviderError> { self.storage.has_object_lock(&self.bucket).await }

    async fn retain_until(&self, key: &str, version: Option<&str>, until: Timestamp) -> Result<(), ProviderError> {
        let version = version.filter(|value| !matches!(*value, "" | "null")).ok_or_else(|| self.provider().refuse(key, Refusal::Unsupported("its bucket keeps no versions to lock")))?;
        self.object(key, Some(version)).retain_until(until, ObjectLockRetentionMode::Compliance).await
    }

    async fn finished(&self) { drop(self.storage.finished().await); }

    async fn discard(&self, prefix: &str, select: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync), concurrency: NonZero<usize>) -> Result<Vec<ProviderError>, ProviderError> {
        Ok(self.storage.abort_uploads(&self.bucket, prefix, select, concurrency).await?.into_iter().map(|(_, failure)| failure).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn received(modified: DateTime) -> Option<Timestamp> { modified.to_jiff().ok() }
