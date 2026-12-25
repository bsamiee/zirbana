use core::future::ready;
use core::num::NonZero;
use core::time::Duration;
use std::time::SystemTime;

use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::{
    DefaultRetention, DeleteMarkerEntry, ObjectLockConfiguration, ObjectLockEnabled, ObjectLockRetention, ObjectLockRetentionMode, ObjectLockRule, ObjectVersion, Tag, Tagging,
};
use futures::{Stream, TryStreamExt, stream};
use itertools::Either;
use zirbana_accounts::http::pages;
use zirbana_accounts::{Provider, ProviderError, Refusal, present};

use crate::client::{ObjectStorage, named, settled};
use crate::objects::is_gone;

// --- [VALUES] --------------------------------------------------------------------------

const DEFAULT_DAYS: &str = "object-lock-default-days";

const RETAINED_DAYS: &str = "object-lock-retained-days";

const UPLOADS_UNTIL: &str = "object-lock-uploads-until";

const CONCURRENT_HOLDS: usize = 64;

const LIST_VERSIONS: &str = "list the bucket's object versions";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Retained {
    pub default_days: Option<u32> = None,
    pub days: Option<u32> = None,
    pub uploads_until: Option<i64> = None,
}

impl Retained {
    pub(super) fn read<'mark>(provider: Provider, marks: impl IntoIterator<Item = (&'mark str, &'mark str)>) -> Result<Self, ProviderError> {
        let read = marks.into_iter().try_fold(Self::default(), |held, (key, value)| match key {
            DEFAULT_DAYS => value.parse().map(|days| Self { default_days: Some(days), ..held }),
            RETAINED_DAYS => value.parse().map(|days| Self { days: Some(days), ..held }),
            UPLOADS_UNTIL => value.parse().map(|until| Self { uploads_until: Some(until), ..held }),
            _ => Ok(held),
        });
        read.map_err(ProviderError::sdk(provider, "read the retention recorded with the bucket"))
    }

    pub(super) fn marks(self) -> [(&'static str, Option<String>); 3] {
        let Self { default_days, days, uploads_until } = self;
        [(DEFAULT_DAYS, default_days.as_ref().map(ToString::to_string)), (RETAINED_DAYS, days.as_ref().map(ToString::to_string)), (UPLOADS_UNTIL, uploads_until.as_ref().map(ToString::to_string))]
    }

    fn owned_days(self, lock: Option<&ObjectLockConfiguration>) -> Option<u32> {
        let held = default_retention(lock).filter(|held| held.mode() == Some(&ObjectLockRetentionMode::Governance) && held.default_event_hold().is_none())?;
        held.days().and_then(|days| u32::try_from(days).ok()).filter(|days| (self.days..=self.default_days).contains(&Some(*days)))
    }

    pub(super) fn restated(self, lock: Option<&ObjectLockConfiguration>, days: Option<u32>) -> Option<(Option<DefaultRetention>, Self)> {
        let held = default_retention(lock).filter(|held| held.mode().is_some());
        let owned = self.owned_days(lock);
        let is_settled = match (days, owned) {
            (None, _) => self == Self::default(),
            (Some(_), Some(_)) => owned == days && self.default_days == days,
            (Some(days), None) => held.is_some_and(|held| period(held) >= days),
        };
        let is_foreign = held.is_some() && owned.is_none();
        let default = days.map_or_else(
            || held.filter(|_| is_foreign).cloned(),
            |days| {
                let mut stated = held.cloned().unwrap_or_else(|| DefaultRetention::builder().mode(ObjectLockRetentionMode::Governance).build());
                (stated.days, stated.years) = (i32::try_from(days).ok(), None);
                Some(stated)
            },
        );
        let next = Self { default_days: days.filter(|_| !is_foreign), days: self.days.min(held.map(period)).min(days), uploads_until: None };
        (!is_settled).then_some((default, next))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn is_enabled(lock: Option<&ObjectLockConfiguration>) -> bool { lock.and_then(ObjectLockConfiguration::object_lock_enabled) == Some(&ObjectLockEnabled::Enabled) }

pub(super) fn enabled(retention: Option<DefaultRetention>) -> ObjectLockConfiguration {
    let rule = retention.map(|retention| ObjectLockRule::builder().default_retention(retention).build());
    ObjectLockConfiguration::builder().object_lock_enabled(ObjectLockEnabled::Enabled).set_rule(rule).build()
}

pub(super) fn default_retention(lock: Option<&ObjectLockConfiguration>) -> Option<&DefaultRetention> { lock?.rule()?.default_retention() }

fn period(default: &DefaultRetention) -> u32 {
    default.days().max(default.years().map(|years| years.saturating_mul(365))).and_then(|days| u32::try_from(days).ok()).unwrap_or_default()
}

impl ObjectStorage {
    pub(super) async fn object_lock(&self, bucket: &str) -> Result<Option<ObjectLockConfiguration>, ProviderError> {
        let answer = self.s3.get_object_lock_configuration().bucket(bucket).send().await.map_err(self.read_error("read the bucket's object lock"));
        Ok(present(answer)?.and_then(|answer| answer.object_lock_configuration))
    }

    pub(super) async fn set_default_retention(&self, bucket: &str, days: Option<u32>) -> Result<(), ProviderError> {
        let (lock, held) = futures::join!(self.object_lock(bucket), self.retained(bucket));
        let (lock, held) = (lock?, held?);
        let Some((_, next)) = held.restated(lock.as_ref(), days) else { return Ok(()) };
        let claim = Retained { default_days: next.default_days.max(held.owned_days(lock.as_ref())), ..next };
        if claim != held {
            self.tag(bucket, &claim.marks()).await?;
        }
        let merged = |current: &Option<ObjectLockConfiguration>| {
            let stated = claim.restated(current.as_ref(), days).map(|(default, _)| default);
            Ok(stated.filter(|default| default.as_ref() != default_retention(current.as_ref())).map(|default| Some(enabled(default))))
        };
        let write = async |stated: Option<ObjectLockConfiguration>| {
            let request = self.s3.put_object_lock_configuration().bucket(bucket).set_object_lock_configuration(stated);
            request.send().await.map(drop).map_err(self.write_error("write the bucket's object lock"))
        };
        settled(async || self.object_lock(bucket).await, merged, write).await?;
        if claim == next { Ok(()) } else { self.tag(bucket, &next.marks()).await.map_err(ProviderError::unconfirmed) }
    }

    // --- [TAGS]

    pub(super) async fn tags(&self, bucket: &str) -> Result<Vec<Tag>, ProviderError> {
        let answer = self.s3.get_bucket_tagging().bucket(bucket).send().await.map_err(self.read_error("read the bucket's tags"));
        Ok(present(answer)?.map_or_default(|answer| answer.tag_set))
    }

    pub(super) async fn retained(&self, bucket: &str) -> Result<Retained, ProviderError> { Retained::read(self.provider, pairs(&self.tags(bucket).await?)) }

    pub(super) async fn tag(&self, bucket: &str, stated: &[(&str, Option<String>)]) -> Result<(), ProviderError> {
        const WRITE: &str = "write the bucket's tags";
        let merged = |held: &Vec<Tag>| {
            let value = |key: &str| held.iter().find(|tag| tag.key() == key).map(Tag::value);
            let is_settled = stated.iter().all(|(key, wanted)| value(key) == wanted.as_deref());
            let others = held.iter().filter(|tag| stated.iter().all(|(key, _)| tag.key() != *key)).cloned().map(Ok);
            let marks = stated.iter().filter_map(|(key, wanted)| Some(Tag::builder().key(*key).value(wanted.as_deref()?).build()));
            (!is_settled).then(|| others.chain(marks).collect::<Result<Vec<_>, _>>().map_err(ProviderError::sdk(self.provider, WRITE))).transpose()
        };
        let write = async |tags: Vec<Tag>| {
            if tags.is_empty() {
                self.s3.delete_bucket_tagging().bucket(bucket).send().await.map(drop).map_err(self.write_error("delete the bucket's tags"))
            } else {
                let tagging = Tagging::builder().set_tag_set(Some(tags)).build().map_err(ProviderError::sdk(self.provider, WRITE))?;
                self.s3.put_bucket_tagging().bucket(bucket).tagging(tagging).send().await.map(drop).map_err(self.write_error(WRITE))
            }
        };
        settled(async || self.tags(bucket).await, merged, write).await.map(drop)
    }

    // --- [VERSIONS]

    pub(super) async fn retain_versions<Recording>(&self, bucket: &str, days: u32, held: Retained, record: impl Fn(Retained) -> Recording) -> Result<(), ProviderError>
    where Recording: Future<Output = Result<(), ProviderError>> {
        let open = self.uploads(bucket, held.uploads_until).await?;
        self.hold_versions(bucket, days).await?;
        match open.into_iter().max_by_key(|(_, begun)| *begun) {
            None => record(Retained { days: Some(days), uploads_until: None, ..held }).await,
            Some((key, begun)) => {
                record(Retained { uploads_until: held.uploads_until.or(Some(begun)), ..held }).await?;
                Err(self.provider.refuse(format_args!("{bucket}/{key}"), Refusal::State("an upload of it began before the retention rule and escapes it. Finish or abort the upload first")))
            }
        }
    }

    async fn uploads(&self, bucket: &str, until: Option<i64>) -> Result<Vec<(String, i64)>, ProviderError> {
        let uploads = self.list_uploads(bucket, "").and_then(|upload| {
            let begun = upload.key.zip(upload.initiated.map(|begun| begun.secs()));
            ready(begun.ok_or_else(|| ProviderError::incomplete(self.provider, format_args!("an unfinished upload of {bucket}"))))
        });
        uploads.try_filter(|(_, begun)| ready(until.is_none_or(|until| *begun <= until))).try_collect().await
    }

    fn versions<'storage>(&'storage self, bucket: &str) -> impl Stream<Item = Result<Either<ObjectVersion, DeleteMarkerEntry>, ProviderError>> + use<'storage> {
        let request = self.s3.list_object_versions().bucket(bucket);
        let listed = pages(self.provider, (None::<String>, None::<String>), move |(key, version)| {
            let answer = request.clone().set_key_marker(key).set_version_id_marker(version).send();
            async move {
                let page = answer.await.map_err(self.read_error(LIST_VERSIONS))?;
                let marker = page.next_key_marker.filter(|marker| !marker.is_empty()).map(|marker| (Some(marker), page.next_version_id_marker));
                let listed = page.versions.into_iter().flatten().map(Either::Left).chain(page.delete_markers.into_iter().flatten().map(Either::Right));
                Ok((listed.collect::<Vec<_>>(), self.next(LIST_VERSIONS, page.is_truncated, marker)))
            }
        });
        listed.map_ok(|listed| stream::iter(listed.into_iter().map(Ok))).try_flatten()
    }

    pub async fn empty(&self, bucket: &str) -> Result<(), ProviderError> {
        let ended = self.abort_uploads(bucket, "", |_, _| true, const { NonZero::new(CONCURRENT_HOLDS).unwrap() }).await?;
        ended.into_iter().next().map_or(Ok(()), |(_, error)| Err(error))?;
        let deleting = self.versions(bucket).map_ok(async |listed| {
            let (key, version) = listed.either(|version| (version.key, version.version_id), |marker| (marker.key, marker.version_id));
            let key = key.ok_or_else(|| ProviderError::incomplete(self.provider, format_args!("an object version of {bucket}")))?;
            let request = self.s3.delete_object().bucket(bucket).key(&key).set_version_id(version.filter(|id| !id.is_empty()));
            match request.bypass_governance_retention(true).send().await {
                Err(error) if is_gone(&error) => Ok(()),
                answer => answer.map(drop).map_err(|error| self.write_error("delete an object version")(named(&key, error))),
            }
        });
        deleting.try_buffer_unordered(CONCURRENT_HOLDS).try_collect().await
    }

    async fn hold_versions(&self, bucket: &str, days: u32) -> Result<(), ProviderError> {
        let period = Duration::from_hours(24 * u64::from(days));
        let held = self.versions(bucket).try_filter_map(async |version| Ok(version.left())).map_ok(async |version| {
            let named = version.key().zip(version.version_id().filter(|id| !id.is_empty())).zip(version.last_modified());
            let ((key, id), written) = named.ok_or_else(|| ProviderError::incomplete(self.provider, format_args!("an object version of {bucket}")))?;
            let written = SystemTime::try_from(*written).map_err(ProviderError::sdk(self.provider, LIST_VERSIONS))?;
            match self.retain_until(bucket, key, id, (written + period).into(), &ObjectLockRetentionMode::Governance).await {
                Err(error) if error.refusal() == Some(Refusal::Absent) => Ok(()),
                retained => retained,
            }
        });
        held.try_buffer_unordered(CONCURRENT_HOLDS).try_collect().await
    }

    pub async fn retain_until(&self, bucket: &str, key: &str, version: &str, until: DateTime, mode: &ObjectLockRetentionMode) -> Result<(), ProviderError> {
        if Some(until) <= self.now() {
            return Ok(());
        }
        let subject = format!("{bucket}/{key}@{version}");
        let held = match self.s3.get_object_retention().bucket(bucket).key(key).version_id(version).send().await {
            Ok(answer) => answer.retention,
            Err(error) if is_gone(&error) => return Err(self.provider.refuse(subject, Refusal::Absent)),
            Err(error) if matches!(error.code(), Some("NoSuchObjectLockConfiguration" | "ObjectLockConfigurationNotFoundError")) => None,
            Err(error) => return Err(ProviderError::unread(subject)(self.read_error("read the retention of an object version")(error))),
        };
        let Some(stated) = extended(held.as_ref(), until, mode) else { return Ok(()) };
        match self.s3.put_object_retention().bucket(bucket).key(key).version_id(version).retention(stated).send().await {
            Err(error) if is_gone(&error) => Err(self.provider.refuse(subject, Refusal::Absent)),
            answer => answer.map(drop).map_err(|error| self.write_error("extend the retention of an object version")(named(subject, error))),
        }
    }
}

pub(super) fn pairs(tags: &[Tag]) -> impl Iterator<Item = (&str, &str)> { tags.iter().map(|tag| (tag.key(), tag.value())) }

fn extended(held: Option<&ObjectLockRetention>, until: DateTime, mode: &ObjectLockRetentionMode) -> Option<ObjectLockRetention> {
    let mut stated = held.cloned().unwrap_or_else(|| ObjectLockRetention::builder().build());
    stated.mode = stated.mode.filter(|current| *current == ObjectLockRetentionMode::Compliance).or_else(|| Some(mode.clone()));
    stated.retain_until_date = stated.retain_until_date.max(Some(until));
    (held != Some(&stated)).then_some(stated)
}
