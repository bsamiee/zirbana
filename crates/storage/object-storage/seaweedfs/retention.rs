use core::time::Duration;

use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::{DefaultRetention, ObjectLockConfiguration, ObjectLockEnabled, ObjectLockRetention, ObjectLockRetentionMode, ObjectLockRule, ObjectVersion, Tag, Tagging};

use crate::buckets::ObjectLock;
use crate::client::ObjectStorage;
use crate::errors::{StorageError, has_code, input_error, read_error, write_error};

// --- [VALUES] --------------------------------------------------------------------------

const RETAINED_DAYS: &str = "object-lock-retained-days";

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectLock {
    pub(super) fn needs_retention(&self, requested: Option<u32>) -> bool {
        let mode = self.mode.as_deref().map(ObjectLockRetentionMode::from);
        match (requested, mode) {
            (None, Some(ObjectLockRetentionMode::Governance)) => true,
            (None, _) => false,
            (Some(days), Some(ObjectLockRetentionMode::Compliance)) => self.days.or_else(|| self.years.map(|years| years.saturating_mul(365))).is_none_or(|minimum| minimum < days),
            (Some(days), Some(ObjectLockRetentionMode::Governance)) => self.days != Some(days),
            (Some(_), _) => true,
        }
    }
}

impl ObjectStorage {
    pub(super) async fn set_default_retention(&self, bucket: &str, days: Option<u32>) -> Result<(), StorageError> {
        const OPERATION: &str = "PutObjectLockConfiguration";
        let current = self.object_lock(bucket).await?;
        if !current.needs_retention(days) {
            return Ok(());
        }
        let days = days.map(i32::try_from).transpose().map_err(input_error(OPERATION, bucket))?;
        let mode = current.mode.as_deref().map_or(ObjectLockRetentionMode::Governance, ObjectLockRetentionMode::from);
        if current.enabled {
            self.mark_retention(bucket, None).await?;
        }
        let rule = days.map(|days| {
            let retention = DefaultRetention::builder().mode(mode).days(days).build();
            ObjectLockRule::builder().default_retention(retention).build()
        });
        let configuration = ObjectLockConfiguration::builder().object_lock_enabled(ObjectLockEnabled::Enabled).set_rule(rule).build();
        self.s3.put_object_lock_configuration().bucket(bucket).object_lock_configuration(configuration).send().await.map(drop).map_err(write_error(OPERATION, bucket))
    }

    pub(super) async fn retain_versions(&self, bucket: &str, days: u32) -> Result<(), StorageError> {
        let active = self.object_lock(bucket).await?;
        let mode = active
            .mode
            .as_deref()
            .filter(|_| active.enabled && (active.days.is_some() || active.years.is_some()))
            .map(ObjectLockRetentionMode::from)
            .ok_or_else(|| StorageError::Refused { subject: bucket.to_owned(), reason: "SeaweedFS has no active bucket retention rule" })?;
        let uploads = self.s3.list_multipart_uploads().bucket(bucket).max_uploads(1).send().await.map_err(read_error("ListMultipartUploads", bucket))?;
        self.retain_listed_versions(bucket, days, &mode).await?;
        if !uploads.uploads().is_empty() || uploads.is_truncated() == Some(true) {
            return Err(StorageError::Refused { subject: bucket.to_owned(), reason: "finish or abort pending multipart uploads before completing the object lock change" });
        }
        self.mark_retention(bucket, Some(days)).await
    }

    pub(super) async fn retained_days(&self, bucket: &str) -> Result<Option<u32>, StorageError> {
        self.retention_tags(bucket)
            .await?
            .iter()
            .find(|tag| tag.key() == RETAINED_DAYS)
            .map(|tag| tag.value().parse().map_err(|source| StorageError::unreadable("GetBucketTagging", bucket, source)))
            .transpose()
    }

    async fn retention_tags(&self, bucket: &str) -> Result<Vec<Tag>, StorageError> {
        const OPERATION: &str = "GetBucketTagging";
        match self.s3.get_bucket_tagging().bucket(bucket).send().await {
            Ok(answer) => Ok(answer.tag_set),
            Err(error) if has_code(&error, "NoSuchTagSet") => Ok(Vec::new()),
            Err(error) => Err(read_error(OPERATION, bucket)(error)),
        }
    }

    async fn mark_retention(&self, bucket: &str, days: Option<u32>) -> Result<(), StorageError> {
        const OPERATION: &str = "PutBucketTagging";
        let mut tags = self.retention_tags(bucket).await?;
        let previous = tags.extract_if(.., |tag| tag.key() == RETAINED_DAYS).next();
        if let Some(days) = days {
            tags.push(Tag::builder().key(RETAINED_DAYS).value(days.to_string()).build().map_err(input_error(OPERATION, bucket))?);
        } else if previous.is_none() {
            return Ok(());
        }
        if tags.is_empty() {
            return self.s3.delete_bucket_tagging().bucket(bucket).send().await.map(drop).map_err(write_error("DeleteBucketTagging", bucket));
        }
        let tagging = Tagging::builder().set_tag_set(Some(tags)).build().map_err(input_error(OPERATION, bucket))?;
        self.s3.put_bucket_tagging().bucket(bucket).tagging(tagging).send().await.map(drop).map_err(write_error(OPERATION, bucket))
    }

    async fn retain_listed_versions(&self, bucket: &str, days: u32, mode: &ObjectLockRetentionMode) -> Result<(), StorageError> {
        const OPERATION: &str = "ListObjectVersions";
        const DAY: Duration = Duration::from_hours(24);
        let seconds = i64::from(days) * DAY.as_secs().cast_signed();
        let mut marker = (None, None);
        loop {
            let found = self.s3.list_object_versions().bucket(bucket).set_key_marker(marker.0.clone()).set_version_id_marker(marker.1.clone()).send().await.map_err(read_error(OPERATION, bucket))?;
            for version in found.versions() {
                self.retain_version(bucket, version, seconds, mode).await?;
            }
            if found.is_truncated() != Some(true) {
                return Ok(());
            }
            let next = (found.next_key_marker, found.next_version_id_marker);
            let advances = next.0.as_deref().is_some_and(|key| !key.is_empty()) && next != marker;
            advances.ok_or_else(|| StorageError::unreadable(OPERATION, bucket, "a truncated page with no advancing version cursor"))?;
            marker = next;
        }
    }

    async fn retain_version(&self, bucket: &str, version: &ObjectVersion, seconds: i64, default_mode: &ObjectLockRetentionMode) -> Result<(), StorageError> {
        const READ: &str = "GetObjectRetention";
        const WRITE: &str = "PutObjectRetention";
        let incomplete = |value: &'static str| StorageError::unreadable("ListObjectVersions", bucket, value);
        let key = version.key().ok_or_else(|| incomplete("an object version without a key"))?;
        let id = version.version_id().filter(|id| !id.is_empty()).ok_or_else(|| incomplete("an object version without an ID"))?;
        let written = version.last_modified().ok_or_else(|| incomplete("an object version without a last modified timestamp"))?;
        let until = DateTime::from_secs_and_nanos(written.secs().saturating_add(seconds), written.subsec_nanos());
        let clock = self.s3.config().time_source().ok_or_else(|| StorageError::unreadable(READ, bucket, "the S3 client has no clock"))?;
        if until <= DateTime::from(clock.now()) {
            return Ok(());
        }
        let subject = format!("{bucket}/{key}@{id}");
        let current = self.s3.get_object_retention().bucket(bucket).key(key).version_id(id).send().await;
        let mode = match current {
            Ok(answer) => {
                let retained = answer.retention().and_then(|hold| hold.mode().zip(hold.retain_until_date()));
                let (mode, expiry) = retained.ok_or_else(|| StorageError::unreadable(READ, &subject, "a version's retention mode or date is missing"))?;
                if expiry >= &until {
                    return Ok(());
                }
                mode.clone()
            }
            Err(error) if gone(&error) => return Ok(()),
            Err(error) if has_code(&error, "ObjectLockConfigurationNotFoundError") => default_mode.clone(),
            Err(error) => return Err(read_error(READ, &subject)(error)),
        };
        let retention = ObjectLockRetention::builder().mode(mode).retain_until_date(until).build();
        match self.s3.put_object_retention().bucket(bucket).key(key).version_id(id).retention(retention).send().await {
            Ok(_) => Ok(()),
            Err(error) if gone(&error) => Ok(()),
            Err(error) => Err(write_error(WRITE, &subject)(error)),
        }
    }
}

fn gone<E: ProvideErrorMetadata>(error: &SdkError<E>) -> bool { matches!(error.as_service_error().and_then(ProvideErrorMetadata::code), Some("NoSuchKey" | "NoSuchVersion")) }
