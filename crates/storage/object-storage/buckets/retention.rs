use core::future::ready;
use core::time::Duration;
use std::time::SystemTime;

use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::{
    DefaultRetention, EventHoldDuration, ObjectLockConfiguration, ObjectLockEnabled, ObjectLockEventHold, ObjectLockRetention, ObjectLockRetentionMode, ObjectLockRule, Tag, Tagging,
};
use futures::{TryStreamExt, stream};
use itertools::Itertools;
use zirbana_accounts::http::pages;
use zirbana_accounts::{Provider, ProviderError, Refusal};

use crate::client::{ObjectStorage, settled};
use crate::objects::is_gone;

// --- [VALUES] --------------------------------------------------------------------------

const DEFAULT_DAYS: &str = "object-lock-default-days";

const RETAINED_DAYS: &str = "object-lock-retained-days";

const UPLOADS_UNTIL: &str = "object-lock-uploads-until";

const CONCURRENT_HOLDS: usize = 64;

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
        let days = held.days().and_then(|days| u32::try_from(days).ok());
        days.filter(|_| self.default_days == days || self.days.is_none() && self.default_days > days)
    }

    pub(super) fn restated(self, lock: Option<&ObjectLockConfiguration>, days: Option<u32>) -> Option<(Option<DefaultRetention>, Self)> {
        let held = default_retention(lock).filter(|held| held.mode().is_some());
        let owned = self.owned_days(lock);
        match days {
            None => (self != Self::default()).then(|| (held.filter(|_| owned.is_none()).cloned(), Self::default())),
            Some(days) if owned.map_or_else(|| held.is_some_and(|held| period(held) >= days), |owned| owned == days) => None,
            Some(days) => {
                let mode = held.and_then(DefaultRetention::mode).unwrap_or(&ObjectLockRetentionMode::Governance);
                let stated = DefaultRetention::builder().mode(mode.clone()).days(i32::try_from(days).unwrap_or(i32::MAX));
                let default = stated.set_default_event_hold(held.and_then(DefaultRetention::default_event_hold).cloned()).build();
                Some((Some(default), Self { default_days: (held.is_none() || owned.is_some()).then_some(days), ..Self::default() }))
            }
        }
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
    let hold = default.default_event_hold();
    let years = default.years().max(hold.and_then(EventHoldDuration::years)).map(|years| years.saturating_mul(365));
    default.days().max(hold.and_then(EventHoldDuration::days)).max(years).and_then(|days| u32::try_from(days).ok()).unwrap_or_default()
}

impl ObjectStorage {
    pub(super) async fn object_lock(&self, bucket: &str) -> Result<Option<ObjectLockConfiguration>, ProviderError> {
        let answer = self.s3.get_object_lock_configuration().bucket(bucket).send().await;
        Ok(self.setting(answer, "ObjectLockConfigurationNotFoundError", "read the bucket's object lock")?.and_then(|answer| answer.object_lock_configuration))
    }

    pub(super) async fn set_default_retention(&self, bucket: &str, days: Option<u32>) -> Result<(), ProviderError> {
        let (lock, held) = futures::join!(self.object_lock(bucket), self.retained(bucket));
        let (lock, held) = (lock?, held?);
        let Some((_, next)) = held.restated(lock.as_ref(), days) else { return Ok(()) };
        let claimed = Retained { default_days: held.owned_days(lock.as_ref()).max(next.default_days), ..Retained::default() };
        self.tag(bucket, &claimed.marks()).await?;
        let merged = |current: &Option<ObjectLockConfiguration>| {
            let stated = claimed.restated(current.as_ref(), days).map(|(default, _)| default);
            Ok(stated.filter(|default| default.as_ref() != default_retention(current.as_ref())).map(|default| Some(enabled(default))))
        };
        let write = async |stated: Option<ObjectLockConfiguration>| {
            let request = self.s3.put_object_lock_configuration().bucket(bucket).set_object_lock_configuration(stated);
            request.send().await.map(drop).map_err(self.write_error("write the bucket's object lock"))
        };
        settled(async || self.object_lock(bucket).await, merged, write).await?;
        self.tag(bucket, &next.marks()).await
    }

    // --- [TAGS]

    pub(super) async fn tags(&self, bucket: &str) -> Result<Vec<Tag>, ProviderError> {
        let answer = self.s3.get_bucket_tagging().bucket(bucket).send().await;
        Ok(self.setting(answer, "NoSuchTagSet", "read the bucket's tags")?.map_or_default(|answer| answer.tag_set))
    }

    pub(super) async fn retained(&self, bucket: &str) -> Result<Retained, ProviderError> { Retained::read(self.provider, self.tags(bucket).await?.iter().map(|tag| (tag.key(), tag.value()))) }

    pub(super) async fn tag(&self, bucket: &str, stated: &[(&str, Option<String>)]) -> Result<(), ProviderError> {
        const WRITE: &str = "write the bucket's tags";
        let merged = |held: &Vec<Tag>| {
            let value = |key: &str| held.iter().find(|tag| tag.key() == key).map(Tag::value);
            let is_settled = stated.iter().all(|(key, wanted)| value(key) == wanted.as_deref());
            let others = held.iter().filter(|tag| stated.iter().all(|(key, _)| tag.key() != *key)).cloned().map(Ok);
            let wanted = stated.iter().filter_map(|(key, wanted)| Some(Tag::builder().key(*key).value(wanted.as_deref()?).build()));
            (!is_settled).then(|| others.chain(wanted).collect::<Result<Vec<_>, _>>().map_err(ProviderError::sdk(self.provider, WRITE))).transpose()
        };
        let write = async |tags: Vec<Tag>| {
            if tags.is_empty() {
                self.s3.delete_bucket_tagging().bucket(bucket).send().await.map(drop).map_err(self.write_error("delete the bucket's tags"))
            } else {
                let tagging = Tagging::builder().set_tag_set(Some(tags)).build().map_err(ProviderError::sdk(self.provider, WRITE))?;
                self.s3.put_bucket_tagging().bucket(bucket).tagging(tagging).send().await.map(drop).map_err(self.write_error(WRITE))
            }
        };
        settled(async || self.tags(bucket).await, merged, write).await
    }

    // --- [VERSIONS]

    pub(super) async fn retain_versions<Recording>(&self, bucket: &str, days: u32, held: Retained, record: impl Fn(Retained) -> Recording) -> Result<(), ProviderError>
    where Recording: Future<Output = Result<(), ProviderError>> {
        let lock = self.object_lock(bucket).await?;
        let mode = default_retention(lock.as_ref()).filter(|default| period(default) >= days).and_then(DefaultRetention::mode);
        let mode = mode.ok_or_else(|| self.provider.refuse(bucket, Refusal::State("it has no default retention as long as its versions are to be held")))?;
        let open = self.uploads(bucket, held.uploads_until).await?;
        let begun = Retained { uploads_until: held.uploads_until.or(open.iter().map(|(_, begun)| *begun).max()), ..held };
        if begun != held {
            record(begun).await?;
        }
        self.hold_versions(bucket, "", days, mode).await?;
        let left = if open.is_empty() { Vec::new() } else { self.uploads(bucket, begun.uploads_until).await? };
        if let Some((key, _)) = left.first() {
            return Err(self.provider.refuse(format_args!("{bucket}/{key}"), Refusal::State("an upload of it began before the retention rule and escapes it. Finish or abort the upload first")));
        }
        for key in open.into_iter().map(|(key, _)| key).unique() {
            self.hold_versions(bucket, &key, days, mode).await?;
        }
        record(Retained { default_days: held.owned_days(lock.as_ref()), days: Some(days), uploads_until: None }).await
    }

    async fn uploads(&self, bucket: &str, until: Option<i64>) -> Result<Vec<(String, i64)>, ProviderError> {
        const LIST: &str = "list the unfinished uploads of the bucket";
        let listed = pages(self.provider, (None::<String>, None::<String>), async |(key, upload)| {
            let page = self.s3.list_multipart_uploads().bucket(bucket).set_key_marker(key).set_upload_id_marker(upload).send().await.map_err(self.read_error(LIST))?;
            let marker = page.next_key_marker.filter(|marker| !marker.is_empty()).map(|marker| (Some(marker), page.next_upload_id_marker));
            Ok((page.uploads.unwrap_or_default(), self.next(LIST, page.is_truncated, marker)))
        });
        let uploads = listed.map_ok(|uploads| stream::iter(uploads.into_iter().map(Ok))).try_flatten().and_then(|upload| {
            let begun = upload.key.zip(upload.initiated.map(|begun| begun.secs()));
            ready(begun.ok_or_else(|| ProviderError::incomplete(self.provider, format_args!("an unfinished upload of {bucket}"))))
        });
        uploads.try_filter(|(_, begun)| ready(until.is_none_or(|until| *begun <= until))).try_collect().await
    }

    async fn hold_versions(&self, bucket: &str, prefix: &str, days: u32, mode: &ObjectLockRetentionMode) -> Result<(), ProviderError> {
        const LIST: &str = "list the bucket's object versions";
        let period = Duration::from_hours(24 * u64::from(days));
        let listed = pages(self.provider, (None::<String>, None::<String>), async |(key, version)| {
            let request = self.s3.list_object_versions().bucket(bucket).prefix(prefix).set_key_marker(key).set_version_id_marker(version);
            let page = request.send().await.map_err(self.read_error(LIST))?;
            let marker = page.next_key_marker.filter(|marker| !marker.is_empty()).map(|marker| (Some(marker), page.next_version_id_marker));
            Ok((page.versions.unwrap_or_default(), self.next(LIST, page.is_truncated, marker)))
        });
        let versions = listed.map_ok(|versions| stream::iter(versions.into_iter().map(Ok))).try_flatten();
        let held = versions.map_ok(async |version| {
            let named = version.key().zip(version.version_id().filter(|id| !id.is_empty())).zip(version.last_modified());
            let ((key, id), written) = named.ok_or_else(|| ProviderError::incomplete(self.provider, format_args!("an object version of {bucket}")))?;
            let written = SystemTime::try_from(*written).map_err(ProviderError::sdk(self.provider, LIST))?;
            self.extend(bucket, key, id, (written + period).into(), |held| held.unwrap_or(mode).clone()).await.map(drop)
        });
        held.try_buffer_unordered(CONCURRENT_HOLDS).try_collect().await
    }

    pub async fn retain_until(&self, bucket: &str, key: &str, version: &str, until: DateTime, mode: &ObjectLockRetentionMode) -> Result<(), ProviderError> {
        let strongest = |held: Option<&ObjectLockRetentionMode>| held.filter(|held| **held == ObjectLockRetentionMode::Compliance).unwrap_or(mode).clone();
        let is_present = self.extend(bucket, key, version, until, strongest).await?;
        is_present.ok_or_else(|| self.provider.refuse(format_args!("{bucket}/{key}@{version}"), Refusal::Absent))
    }

    async fn extend(&self, bucket: &str, key: &str, version: &str, until: DateTime, mode: impl Fn(Option<&ObjectLockRetentionMode>) -> ObjectLockRetentionMode) -> Result<bool, ProviderError> {
        const EXTEND: &str = "extend the retention of an object version";
        if Some(until) <= self.now() {
            return Ok(true);
        }
        let subject = format!("{bucket}/{key}@{version}");
        let held = match self.s3.get_object_retention().bucket(bucket).key(key).version_id(version).send().await {
            Ok(answer) => answer.retention,
            Err(error) if is_gone(&error) => return Ok(false),
            Err(error) if matches!(error.code(), Some("NoSuchObjectLockConfiguration" | "ObjectLockConfigurationNotFoundError")) => None,
            Err(error) => return Err(ProviderError::unread(subject)(self.read_error("read the retention of an object version")(error))),
        };
        let Some(stated) = extended(held.as_ref(), until, mode(held.as_ref().and_then(ObjectLockRetention::mode))) else { return Ok(true) };
        match self.s3.put_object_retention().bucket(bucket).key(key).version_id(version).retention(stated).send().await {
            Ok(_) => Ok(true),
            Err(error) if is_gone(&error) => Ok(false),
            Err(error) => {
                let failed = self.write_error(EXTEND)(error);
                let source = format!("{subject}: {failed}").into();
                let named = ProviderError::Sdk { provider: self.provider, operation: EXTEND, status: failed.status(), after: failed.retry_after(), source };
                Err(if failed.rejected() { named } else { named.unconfirmed() })
            }
        }
    }
}

fn extended(held: Option<&ObjectLockRetention>, until: DateTime, mode: ObjectLockRetentionMode) -> Option<ObjectLockRetention> {
    let end = held.and_then(ObjectLockRetention::retain_until_date).copied();
    let event = held.filter(|held| held.event_hold() == Some(&ObjectLockEventHold::On));
    let is_held = end >= Some(until) && held.and_then(ObjectLockRetention::mode) == Some(&mode);
    let stated = ObjectLockRetention::builder().mode(mode).set_retain_until_date(end.max(Some(until)));
    let stated = stated.set_event_hold(event.and_then(ObjectLockRetention::event_hold).cloned()).set_event_hold_duration(event.and_then(ObjectLockRetention::event_hold_duration).cloned());
    (!is_held).then(|| stated.build())
}
