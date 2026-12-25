use core::time::Duration;

use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::{DefaultRetention, ObjectLockConfiguration, ObjectLockEnabled, ObjectLockRetention, ObjectLockRetentionMode, ObjectLockRule, ObjectVersion, Tag, Tagging};
use futures::TryStreamExt;
use zirbana_accounts::http::pages;
use zirbana_accounts::{Provider, ProviderError, Refusal};

use crate::client::{ObjectStorage, has_code};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RETAINED_DAYS: &str = "object-lock-retained-days";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn retained_days<'mark>(provider: Provider, marks: impl IntoIterator<Item = (&'mark str, &'mark str)>) -> Result<Option<u32>, ProviderError> {
    let marked = marks.into_iter().find(|(key, _)| *key == RETAINED_DAYS).map(|(_, days)| days.parse());
    marked.transpose().map_err(ProviderError::sdk(provider, "read the retention recorded with the bucket"))
}

pub(super) fn is_enabled(lock: Option<&ObjectLockConfiguration>) -> bool { lock.and_then(ObjectLockConfiguration::object_lock_enabled) == Some(&ObjectLockEnabled::Enabled) }

pub(super) fn enabled(retention: Option<DefaultRetention>) -> ObjectLockConfiguration {
    let rule = retention.map(|retention| ObjectLockRule::builder().default_retention(retention).build());
    ObjectLockConfiguration::builder().object_lock_enabled(ObjectLockEnabled::Enabled).set_rule(rule).build()
}

pub(super) fn default_retention(lock: Option<&ObjectLockConfiguration>) -> Option<&DefaultRetention> { lock?.rule()?.default_retention() }

pub(super) fn needs_retention(lock: Option<&ObjectLockConfiguration>, requested: Option<u32>) -> bool {
    let held = default_retention(lock);
    let days = held.and_then(|held| u32::try_from(held.days()?).ok());
    match (requested, held.and_then(DefaultRetention::mode)) {
        (None, Some(ObjectLockRetentionMode::Governance)) => true,
        (None, _) => false,
        (Some(wanted), Some(ObjectLockRetentionMode::Compliance)) => {
            let years = || held.and_then(|held| u32::try_from(held.years()?).ok()).map(|years| years.saturating_mul(365));
            days.or_else(years).is_none_or(|minimum| minimum < wanted)
        }
        (Some(wanted), Some(ObjectLockRetentionMode::Governance)) => days != Some(wanted),
        (Some(_), _) => true,
    }
}

impl ObjectStorage {
    pub(super) async fn object_lock(&self, bucket: &str) -> Result<Option<ObjectLockConfiguration>, ProviderError> {
        let answer = self.s3.get_object_lock_configuration().bucket(bucket).send().await;
        Ok(self.setting(answer, "ObjectLockConfigurationNotFoundError", "read the bucket's object lock")?.and_then(|answer| answer.object_lock_configuration))
    }

    pub(super) async fn set_default_retention(&self, bucket: &str, days: Option<u32>) -> Result<(), ProviderError> {
        const WRITE: &str = "write the bucket's object lock";
        let current = self.object_lock(bucket).await?;
        if !needs_retention(current.as_ref(), days) {
            return Ok(());
        }
        let is_released = days.is_none();
        let days = days.map(i32::try_from).transpose().map_err(ProviderError::sdk(self.provider, WRITE))?;
        let mode = default_retention(current.as_ref()).and_then(DefaultRetention::mode).unwrap_or(&ObjectLockRetentionMode::Governance);
        if is_enabled(current.as_ref()) && !is_released {
            self.tag(bucket, RETAINED_DAYS, None).await?;
        }
        let configuration = enabled(days.map(|days| DefaultRetention::builder().mode(mode.clone()).days(days).build()));
        self.s3.put_object_lock_configuration().bucket(bucket).object_lock_configuration(configuration).send().await.map_err(self.write_error(WRITE))?;
        if is_released { self.tag(bucket, RETAINED_DAYS, None).await } else { Ok(()) }
    }

    // --- [TAGS]

    pub(super) async fn tags(&self, bucket: &str) -> Result<Vec<Tag>, ProviderError> {
        let answer = self.s3.get_bucket_tagging().bucket(bucket).send().await;
        Ok(self.setting(answer, "NoSuchTagSet", "read the bucket's tags")?.map_or_default(|answer| answer.tag_set))
    }

    pub(super) async fn tag(&self, bucket: &str, key: &str, value: Option<String>) -> Result<(), ProviderError> {
        const WRITE: &str = "write the bucket's tags";
        let held = self.tags(bucket).await?;
        let previous = held.iter().find(|tag| tag.key() == key).map(Tag::value);
        if previous == value.as_deref() {
            return Ok(());
        }
        let stated = value.map(|value| Tag::builder().key(key).value(value).build()).transpose().map_err(ProviderError::sdk(self.provider, WRITE))?;
        match held.into_iter().filter(|tag| tag.key() != key).chain(stated).collect::<Vec<_>>() {
            tags if tags.is_empty() => self.s3.delete_bucket_tagging().bucket(bucket).send().await.map(drop).map_err(self.write_error("delete the bucket's tags")),
            tags => {
                let tagging = Tagging::builder().set_tag_set(Some(tags)).build().map_err(ProviderError::sdk(self.provider, WRITE))?;
                self.s3.put_bucket_tagging().bucket(bucket).tagging(tagging).send().await.map(drop).map_err(self.write_error(WRITE))
            }
        }
    }

    // --- [VERSIONS]

    pub(super) async fn retain_versions(&self, bucket: &str, days: u32) -> Result<(), ProviderError> {
        const LIST: &str = "list the bucket's object versions";
        const DAY: Duration = Duration::from_hours(24);
        let lock = self.object_lock(bucket).await?;
        let active = default_retention(lock.as_ref()).filter(|held| is_enabled(lock.as_ref()) && (held.days().is_some() || held.years().is_some()));
        let mode = active.and_then(DefaultRetention::mode).ok_or_else(|| self.provider.refuse(bucket, Refusal::State("it has no active retention rule")))?;
        let uploads = self.s3.list_multipart_uploads().bucket(bucket).max_uploads(1).send().await.map_err(self.read_error("list the unfinished uploads of the bucket"))?;
        let seconds = i64::from(days) * DAY.as_secs().cast_signed();
        let listed = pages(self.provider, (None::<String>, None::<String>), async |(key, version)| {
            let request = self.s3.list_object_versions().bucket(bucket).set_key_marker(key).set_version_id_marker(version);
            let page = request.send().await.map_err(self.read_error(LIST))?;
            let marker = page.next_key_marker.filter(|marker| !marker.is_empty()).map(|marker| (Some(marker), page.next_version_id_marker));
            Ok((page.versions.unwrap_or_default(), self.next(LIST, page.is_truncated, marker)))
        });
        listed
            .try_for_each(async |versions| {
                for version in &versions {
                    self.retain_version(bucket, version, seconds, mode).await?;
                }
                Ok(())
            })
            .await?;
        let is_settled = uploads.uploads().is_empty() && uploads.is_truncated() != Some(true);
        is_settled.ok_or_else(|| self.provider.refuse(bucket, Refusal::State("finish or abort its pending multipart uploads before completing the object lock change")))
    }

    async fn retain_version(&self, bucket: &str, version: &ObjectVersion, seconds: i64, default_mode: &ObjectLockRetentionMode) -> Result<(), ProviderError> {
        let named = version.key().zip(version.version_id().filter(|id| !id.is_empty())).zip(version.last_modified());
        let ((key, id), written) = named.ok_or_else(|| ProviderError::incomplete(self.provider, format_args!("an object version of {bucket}")))?;
        let until = DateTime::from_secs_and_nanos(written.secs().saturating_add(seconds), written.subsec_nanos());
        self.retain_until(bucket, key, id, until, default_mode).await
    }

    pub async fn retain_until(&self, bucket: &str, key: &str, version: &str, until: DateTime, default_mode: &ObjectLockRetentionMode) -> Result<(), ProviderError> {
        const READ: &str = "read the retention of an object version";
        let subject = || format!("{bucket}/{key}@{version}");
        let clock = self.s3.config().time_source().ok_or_else(|| ProviderError::sdk(self.provider, READ)("the client has no clock"))?;
        if until <= DateTime::from(clock.now()) {
            return Ok(());
        }
        let held = match self.s3.get_object_retention().bucket(bucket).key(key).version_id(version).send().await {
            Ok(answer) => answer.retention,
            Err(error) if is_gone(&error) => return Ok(()),
            Err(error) if has_code(&error, "NoSuchObjectLockConfiguration") || has_code(&error, "ObjectLockConfigurationNotFoundError") => None,
            Err(error) => return Err(ProviderError::unread(subject())(self.read_error(READ)(error))),
        };
        let mode = match held.as_ref().map(|hold| (hold.mode(), hold.retain_until_date())) {
            None | Some((None, None)) => default_mode,
            Some((Some(_), Some(expiry))) if expiry >= &until => return Ok(()),
            Some((Some(mode), Some(_))) => mode,
            Some(_) => return Err(ProviderError::incomplete(self.provider, subject())),
        };
        let retention = ObjectLockRetention::builder().mode(mode.clone()).retain_until_date(until).build();
        match self.s3.put_object_retention().bucket(bucket).key(key).version_id(version).retention(retention).send().await {
            Err(error) if !is_gone(&error) => Err(self.write_error("extend the retention of an object version")(error)),
            _ => Ok(()),
        }
    }
}

fn is_gone<E: ProvideErrorMetadata>(error: &SdkError<E>) -> bool { matches!(error.as_service_error().and_then(ProvideErrorMetadata::code), Some("NoSuchKey" | "NoSuchVersion")) }
