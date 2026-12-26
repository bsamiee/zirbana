use core::{future::ready, num::NonZero, time::Duration};

use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::{DefaultRetention, DeleteMarkerEntry, ObjectLockConfiguration, ObjectLockEnabled, ObjectLockRetention, ObjectLockRetentionMode, ObjectLockRule, ObjectVersion, Tag, Tagging};
use futures::{Stream, TryFutureExt, TryStreamExt};
use itertools::Either;
use zirbana_accounts::{Provider, ProviderError, Refusal, present};

use super::{UNREPRESENTABLE, replace_managed};
use crate::objects::is_missing_object;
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

    fn versions<'storage>(&'storage self, bucket: &str) -> impl Stream<Item = Result<Either<ObjectVersion, DeleteMarkerEntry>, ProviderError>> + use<'storage> {
        let request = self.s3.list_object_versions().bucket(bucket);
        self.paginate("list the bucket's object versions", move |[key, version]| {
            let answer = request.clone().set_key_marker(key).set_version_id_marker(version).send();
            answer.map_ok(|page| {
                let listed = page.versions.into_iter().flatten().map(Either::Left).chain(page.delete_markers.into_iter().flatten().map(Either::Right));
                (listed.collect(), page.is_truncated, [page.next_key_marker, page.next_version_id_marker])
            })
        })
    }

    pub async fn empty(&self, bucket: &str) -> Result<(), ProviderError> {
        let ended = self.abort_uploads(bucket, "", |_, _| true, CONCURRENT_HOLDS).await?;
        ended.into_iter().next().map_or(Ok(()), |(_, error)| Err(error))?;
        let deleting = self.versions(bucket).map_ok(async |listed| {
            let (key, version) = listed.either(|version| (version.key, version.version_id), |marker| (marker.key, marker.version_id));
            let key = key.ok_or_else(|| ProviderError::incomplete(self.provider, format_args!("an object version of {bucket}")))?;
            let request = self.s3.delete_object().bucket(bucket).key(&key).set_version_id(version.filter(|id| !id.is_empty())).bypass_governance_retention(true);
            present(request.send().await.map_err(|error| self.write_error("delete an object version")(with_subject(&key, error)))).map(drop)
        });
        deleting.try_buffer_unordered(CONCURRENT_HOLDS.get()).try_collect().await
    }

    async fn hold_versions(&self, bucket: &str, days: u32) -> Result<(), ProviderError> {
        let held = self.versions(bucket).try_filter_map(async |version| Ok(version.left())).map_ok(async |version| {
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
        if Some(until) <= self.now() {
            return Ok(());
        }
        let subject = format!("{bucket}/{key}@{version}");
        let found = self.read("read the retention of an object version", self.s3.get_object_retention().bucket(bucket).key(key).version_id(version).send()).await;
        let held = found.map_err(ProviderError::unread(&subject))?.and_then(|answer| answer.retention);
        let mut stated = held.clone().unwrap_or_else(|| ObjectLockRetention::builder().build());
        stated.mode = stated.mode.filter(|current| *current == ObjectLockRetentionMode::Compliance).or_else(|| Some(mode.clone()));
        stated.retain_until_date = stated.retain_until_date.max(Some(until));
        if held.as_ref() == Some(&stated) {
            return Ok(());
        }
        match self.s3.put_object_retention().bucket(bucket).key(key).version_id(version).retention(stated).send().await {
            Err(error) if is_missing_object(&error) => Err(self.provider.refuse(subject, Refusal::Absent)),
            answer => answer.map(drop).map_err(|error| self.write_error("extend the retention of an object version")(with_subject(subject, error))),
        }
    }
}

pub(super) fn pairs(tags: &[Tag]) -> impl Iterator<Item = (&str, &str)> { tags.iter().map(|tag| (tag.key(), tag.value())) }
