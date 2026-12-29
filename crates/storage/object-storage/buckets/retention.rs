use core::{future::ready, num::NonZero, time::Duration};

use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::{DefaultRetention, ObjectLockConfiguration, ObjectLockEnabled, ObjectLockRetention, ObjectLockRetentionMode, ObjectLockRule, Tag, Tagging};
use futures::{StreamExt, TryStreamExt};
use zirbana_accounts::{Provider, ProviderError, Refusal};

use super::{Enforcement, UNREPRESENTABLE, replace_managed};
use crate::objects::{is_missing_object, write_objects};
use crate::s3::{ObjectStorage, with_subject};

// --- [VALUES] --------------------------------------------------------------------------

const DEFAULT_DAYS: &str = "object-lock-default-days";

const RETAINED_DAYS: &str = "object-lock-retained-days";

const UPLOADS_UNTIL: &str = "object-lock-uploads-until";

const CONCURRENT_HOLDS: NonZero<usize> = NonZero::new(64).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct ObjectLock {
    pub default_retention: Option<DefaultRetention>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetentionState {
    pub default_days: Option<u32> = None,
    pub version_days: Option<u32> = None,
    pub multipart_cutoff: Option<i64> = None,
}

impl RetentionState {
    pub(super) fn from_metadata<'mark>(provider: Provider, marks: impl IntoIterator<Item = (&'mark str, &'mark str)>) -> Result<Self, ProviderError> {
        let read = marks.into_iter().try_fold(Self::default(), |held, (key, value)| match key {
            DEFAULT_DAYS => value.parse().map(|days| Self { default_days: Some(days), ..held }),
            RETAINED_DAYS => value.parse().map(|days| Self { version_days: Some(days), ..held }),
            UPLOADS_UNTIL => value.parse().map(|until| Self { multipart_cutoff: Some(until), ..held }),
            _ => Ok(held),
        });
        read.map_err(ProviderError::sdk(provider, "read the retention recorded with the bucket"))
    }

    pub(super) fn metadata(self) -> [(&'static str, Option<String>); 3] {
        let Self { default_days, version_days, multipart_cutoff } = self;
        [
            (DEFAULT_DAYS, default_days.as_ref().map(ToString::to_string)),
            (RETAINED_DAYS, version_days.as_ref().map(ToString::to_string)),
            (UPLOADS_UNTIL, multipart_cutoff.as_ref().map(ToString::to_string)),
        ]
    }

    fn owned_days(self, lock: Option<&ObjectLock>) -> Option<u32> {
        let held = lock?.default_retention.as_ref().filter(|held| held.mode() == Some(&ObjectLockRetentionMode::Governance) && held.default_event_hold().is_none())?;
        held.days().and_then(|days| u32::try_from(days).ok()).filter(|days| (self.version_days..=self.default_days).contains(&Some(*days)))
    }

    pub(super) fn default_retention_update(self, lock: Option<&ObjectLock>, days: Option<u32>) -> Option<(Option<DefaultRetention>, Self)> {
        let held = lock.and_then(|lock| lock.default_retention.as_ref()).filter(|held| held.mode().is_some());
        let period = held.and_then(|held| held.days().max(held.years().map(|years| years.saturating_mul(365))).and_then(|count| u32::try_from(count).ok()));
        let owned = self.owned_days(lock);
        let is_settled = match (days, owned) {
            (None, _) => self == Self::default(),
            (Some(_), Some(_)) => owned == days && self.default_days == days,
            (Some(_), None) => period >= days,
        };
        (!is_settled).then(|| {
            let is_foreign = held.is_some() && owned.is_none();
            let default = match days {
                Some(days) => {
                    let mut stated = held.cloned().unwrap_or_else(|| DefaultRetention::builder().mode(ObjectLockRetentionMode::Governance).build());
                    (stated.days, stated.years) = (i32::try_from(days).ok(), None);
                    Some(stated)
                }
                None => held.filter(|_| is_foreign).cloned(),
            };
            (default, Self { default_days: days.filter(|_| !is_foreign), version_days: self.version_days.min(period).min(days), multipart_cutoff: None })
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub async fn has_object_lock(&self, bucket: &str) -> Result<bool, ProviderError> { Ok(self.capabilities.object_lock && self.object_lock(bucket).await?.is_some()) }

    pub(super) async fn object_lock(&self, bucket: &str) -> Result<Option<ObjectLock>, ProviderError> {
        let answer = self.read("read the bucket's object lock", self.s3.get_object_lock_configuration().bucket(bucket).send()).await?;
        let enabled = answer.and_then(|answer| answer.object_lock_configuration).filter(|lock| lock.object_lock_enabled == Some(ObjectLockEnabled::Enabled));
        Ok(enabled.map(|lock| ObjectLock { default_retention: lock.rule.and_then(|rule| rule.default_retention) }))
    }

    pub(super) async fn set_default_retention(&self, bucket: &str, days: Option<u32>) -> Result<(), ProviderError> {
        let (lock, held) = futures::join!(self.object_lock(bucket), self.retention(bucket));
        let (lock, held) = (lock?, held?);
        let Some((_, next)) = held.default_retention_update(lock.as_ref(), days) else { return Ok(()) };
        let claim = RetentionState { default_days: next.default_days.max(held.owned_days(lock.as_ref())), ..next };
        if claim != held {
            self.tag(bucket, &claim.metadata()).await?;
        }
        let merged = |current: &Option<ObjectLock>| {
            let standing = current.as_ref().and_then(|current| current.default_retention.as_ref());
            let stated = claim.default_retention_update(current.as_ref(), days).filter(|(default, _)| default.as_ref() != standing);
            Ok(stated.map(|(default_retention, _)| Some(ObjectLock { default_retention })))
        };
        let write = |stated: Option<ObjectLock>| {
            let rule = stated.and_then(|stated| stated.default_retention).map(|retention| ObjectLockRule::builder().default_retention(retention).build());
            let enabled = ObjectLockConfiguration::builder().object_lock_enabled(ObjectLockEnabled::Enabled).set_rule(rule).build();
            self.write("write the bucket's object lock", self.s3.put_object_lock_configuration().bucket(bucket).object_lock_configuration(enabled).send())
        };
        self.reconcile(bucket, || self.object_lock(bucket), merged, write).await?;
        if claim == next { Ok(()) } else { self.tag(bucket, &next.metadata()).await.map_err(ProviderError::unconfirmed) }
    }

    // --- [TAGS]

    pub(super) async fn tags(&self, bucket: &str) -> Result<Vec<Tag>, ProviderError> {
        Ok(self.read("read the bucket's tags", self.s3.get_bucket_tagging().bucket(bucket).send()).await?.map_or_default(|answer| answer.tag_set))
    }

    pub(super) async fn retention(&self, bucket: &str) -> Result<RetentionState, ProviderError> { RetentionState::from_metadata(self.provider, pairs(&self.tags(bucket).await?)) }

    pub(super) async fn tag(&self, bucket: &str, stated: &[(&str, Option<String>)]) -> Result<(), ProviderError> {
        const WRITE: &str = "write the bucket's tags";
        let merged = |held: &Vec<Tag>| {
            let marks = stated.iter().filter_map(|(key, mark)| Some(Tag::builder().key(*key).value(mark.as_deref()?).build()));
            let marks = marks.collect::<Result<Vec<_>, _>>().map_err(|_| UNREPRESENTABLE)?;
            Ok(replace_managed(held, |tag| stated.iter().any(|(key, _)| tag.key() == *key), marks, PartialEq::eq))
        };
        let write = async |tags| match Tagging::builder().set_tag_set(Some(tags)).build() {
            Ok(marked) if marked.tag_set.is_empty() => self.write("delete the bucket's tags", self.s3.delete_bucket_tagging().bucket(bucket).send()).await,
            Ok(marked) => self.write(WRITE, self.s3.put_bucket_tagging().bucket(bucket).tagging(marked).send()).await,
            Err(error) => Err(ProviderError::sdk(self.provider, WRITE)(error)),
        };
        self.reconcile(bucket, || self.tags(bucket), merged, write).await.map(drop)
    }

    // --- [VERSIONS]

    pub(super) async fn retain_versions(&self, bucket: &str, days: u32, held: RetentionState) -> Result<(RetentionState, Result<(), ProviderError>), ProviderError> {
        let uploads = self.list_uploads(bucket, "").and_then(|upload| {
            let begun = upload.key.zip(upload.initiated.map(|begun| begun.secs()));
            ready(begun.ok_or_else(|| ProviderError::incomplete(self.provider, format_args!("an unfinished upload of {bucket}"))))
        });
        let latest = uploads
            .try_filter(|(_, begun)| ready(held.multipart_cutoff.is_none_or(|until| *begun <= until)))
            .try_fold(None, |latest, upload| ready(Ok(Option::into_iter(latest).chain([upload]).max_by_key(|(_, begun)| *begun))))
            .await?;
        self.hold_versions(bucket, days).await?;
        Ok(match latest {
            None => (RetentionState { version_days: Some(days), multipart_cutoff: None, ..held }, Ok(())),
            Some((key, begun)) => {
                let refusal = Refusal::State("an upload of it began before the retention rule and escapes it. Finish or abort the upload first");
                (RetentionState { multipart_cutoff: held.multipart_cutoff.or(Some(begun)), ..held }, Err(self.provider.refuse(format_args!("{bucket}/{key}"), refusal)))
            }
        })
    }

    pub async fn empty(&self, bucket: &str) -> Result<(), ProviderError> {
        let incomplete = || ProviderError::incomplete(self.provider, format_args!("an object version of {bucket}"));
        let named = |key: Option<String>| key.filter(|key| !key.is_empty()).ok_or_else(incomplete);
        let contents = if self.capabilities.keeps_versions() {
            let versions = self.list_object_versions(bucket, "").and_then(async |entry| {
                let (key, version, etag) = entry.either(|object| (object.key, object.version_id, Some(object.e_tag)), |marker| (marker.key, marker.version_id, None));
                let (key, version) = (named(key)?, version.filter(|id| !id.is_empty()).ok_or_else(incomplete)?);
                let condition = etag
                    .filter(|_| version == "null")
                    .map(|etag| {
                        (self.capabilities.conditional_deletes != Enforcement::Unsupported)
                            .ok_or_else(|| self.provider.refuse(&key, Refusal::Unsupported("it cannot condition deletion on the object's ETag")))?;
                        etag.filter(|value| !value.is_empty() && value != "*").ok_or_else(incomplete)
                    })
                    .transpose()?;
                Ok((key, Some(version), condition))
            });
            versions.left_stream()
        } else {
            self.list_objects(bucket, "").and_then(async |object| Ok((named(object.key)?, None::<String>, None::<String>))).right_stream()
        };
        let listed = match Box::pin(contents.try_collect::<Vec<_>>()).await {
            Err(error) if error.status() == Some(http::StatusCode::NOT_FOUND) && self.locate_bucket(bucket).await?.is_none() => return Ok(()),
            listed => listed?,
        };
        let ended = self.abort_uploads(bucket, "", |_, _| true, CONCURRENT_HOLDS).await?;
        ended.into_iter().next().map_or(Ok(()), |(_, error)| Err(error))?;
        let deleting = listed.into_iter().map(async |(key, version, etag)| self.remove_object(bucket, &key, version.as_deref(), etag, true).await);
        write_objects(deleting, CONCURRENT_HOLDS).await.map(drop)
    }

    async fn hold_versions(&self, bucket: &str, days: u32) -> Result<(), ProviderError> {
        let held = self.list_object_versions(bucket, "").try_filter_map(async |version| Ok(version.left())).map_ok(async |version| {
            let identified = version.key().zip(version.version_id().filter(|id| !id.is_empty())).zip(version.last_modified());
            let ((key, id), written) = identified.ok_or_else(|| ProviderError::incomplete(self.provider, format_args!("an object version of {bucket}")))?;
            let until = DateTime::from_secs(written.secs() + 1 + Duration::from_hours(24).as_secs().cast_signed() * i64::from(days));
            match self.retain_until(bucket, key, id, until, &ObjectLockRetentionMode::Governance).await {
                Err(error) if error.refusal() == Some(Refusal::Absent) => Ok(()),
                retained => retained,
            }
        });
        held.try_buffer_unordered(CONCURRENT_HOLDS.get()).try_collect().await
    }

    pub async fn retain_until(&self, bucket: &str, key: &str, version: &str, until: DateTime, mode: &ObjectLockRetentionMode) -> Result<(), ProviderError> {
        self.capabilities.object_lock.ok_or_else(|| self.provider.refuse(bucket, Refusal::Unsupported("it cannot lock an object version")))?;
        let selected = self.object_version(key, Some(version))?;
        if Some(until) <= self.now() {
            return Ok(());
        }
        let subject = format!("{bucket}/{key}@{version}");
        let found = self.read("read the retention of an object version", self.s3.get_object_retention().bucket(bucket).key(key).set_version_id(selected).send()).await;
        let held = found.map_err(ProviderError::unread(&subject))?.and_then(|answer| answer.retention);
        let mut stated = held.clone().unwrap_or_else(|| ObjectLockRetention::builder().build());
        stated.mode = stated.mode.filter(|current| *current == ObjectLockRetentionMode::Compliance).or_else(|| Some(mode.clone()));
        stated.retain_until_date = stated.retain_until_date.max(Some(until));
        if held.as_ref() == Some(&stated) {
            return Ok(());
        }
        match self.s3.put_object_retention().bucket(bucket).key(key).version_id(version).retention(stated).send().await {
            Err(error) if is_missing_object(error.code()) => Err(self.provider.refuse(subject, Refusal::Absent)),
            answer => answer.map(drop).map_err(|error| self.write_error("extend the retention of an object version")(with_subject(subject, error))),
        }
    }
}

pub(super) fn pairs(tags: &[Tag]) -> impl Iterator<Item = (&str, &str)> { tags.iter().map(|tag| (tag.key(), tag.value())) }
