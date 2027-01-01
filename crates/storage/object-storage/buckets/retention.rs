use core::{future::ready, time::Duration};
use std::collections::BTreeMap;

use aws_sdk_s3::types::{DefaultRetention, EventHoldDuration, ObjectLockConfiguration, ObjectLockEnabled, ObjectLockRetentionMode, ObjectLockRule};
use futures::TryStreamExt;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::{DisplayFromStr, serde_as};
use zirbana_accounts::{Provider, ProviderError, Refusal};

use super::{Document, revise};
use crate::objects::Object;
use crate::s3::ObjectStorage;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const SECONDS_PER_DAY: u64 = Duration::from_hours(24).as_secs();

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ObjectLock {
    pub enabled: bool,
    #[serde_as(as = "Option<DisplayFromStr>")]
    #[schemars(with = "Option<String>")]
    pub mode: Option<ObjectLockRetentionMode>,
    pub days: Option<i32>,
    pub event_hold_days: Option<i32>,
}

impl ObjectLock {
    pub(super) fn in_days(days: Option<i32>, years: Option<i32>) -> Option<i32> { days.or(years.map(|years| years.saturating_mul(365))) }

    fn retention_days(&self) -> Option<u16> {
        let has_rule = self.mode.is_some() || self.event_hold_days.is_some();
        has_rule.then(|| self.days.map_or(0, |days| u16::try_from(days).unwrap_or(u16::MAX)))
    }
}

impl Document<ObjectStorage> for ObjectLock {
    async fn read(store: &ObjectStorage, bucket: &str) -> Result<Self, ProviderError> {
        let answer = store.read(store.s3.get_object_lock_configuration().bucket(bucket).send()).await?;
        let enabled = answer.and_then(|answer| answer.object_lock_configuration).filter(|lock| lock.object_lock_enabled == Some(ObjectLockEnabled::Enabled));
        Ok(enabled.map_or_default(|lock| {
            let retention = lock.rule.and_then(|rule| rule.default_retention).unwrap_or_else(|| DefaultRetention::builder().build());
            let event_hold_days = retention.default_event_hold.and_then(|hold| Self::in_days(hold.days, hold.years));
            Self { enabled: true, mode: retention.mode, days: Self::in_days(retention.days, retention.years), event_hold_days }
        }))
    }

    async fn write(self, store: &ObjectStorage, bucket: &str) -> Result<(), ProviderError> {
        let rule = self.retention_days().map(|_| {
            let event_hold = self.event_hold_days.map(|days| EventHoldDuration::builder().days(days).build());
            let retention = DefaultRetention::builder().set_mode(self.mode).set_days(self.days).set_default_event_hold(event_hold).build();
            ObjectLockRule::builder().default_retention(retention).build()
        });
        let enabled = ObjectLockConfiguration::builder().object_lock_enabled(ObjectLockEnabled::Enabled).set_rule(rule).build();
        store.write(store.s3.put_object_lock_configuration().bucket(bucket).object_lock_configuration(enabled).send()).await
    }
}

#[serde_as]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RetentionRecord {
    #[serde(rename = "object-lock-default-days")]
    #[serde_as(as = "Option<DisplayFromStr>")]
    pub(super) default_days: Option<u16>,
    #[serde(rename = "object-lock-retained-days")]
    #[serde_as(as = "Option<DisplayFromStr>")]
    pub(super) version_days: Option<u16>,
    #[serde(rename = "object-lock-uploads-until")]
    #[serde_as(as = "Option<DisplayFromStr>")]
    multipart_cutoff: Option<i64>,
}

impl RetentionRecord {
    pub(super) const fn active(days: Option<u16>) -> Self { Self { default_days: days, version_days: days, multipart_cutoff: None } }

    pub(super) fn marks(self) -> Vec<(String, Option<String>)> {
        let marks = if let Value::Object(marks) = json!(self) { Some(marks) } else { None };
        marks.into_iter().flatten().map(|(key, mark)| (key, mark.as_str().map(str::to_owned))).collect()
    }
}

#[derive(Debug)]
pub(crate) struct Retention {
    pub(super) lock: ObjectLock,
    pub(super) recorded: RetentionRecord,
}

impl Retention {
    pub(super) const NONE: Self = Self { lock: ObjectLock { enabled: false, mode: None, days: None, event_hold_days: None }, recorded: RetentionRecord::active(None) };

    pub(super) fn read(provider: Provider, lock: ObjectLock, marks: &BTreeMap<String, String>) -> Result<Self, ProviderError> { provider.decode(json!(marks)).map(|recorded| Self { lock, recorded }) }

    pub(crate) fn is_recorded(&self) -> bool { self.recorded != RetentionRecord::default() }
    pub(super) fn is_settled(&self, days: Option<u16>) -> bool { self.merged(days).is_none() && self.recorded.version_days >= days }
    pub(super) fn held_days(&self) -> Option<u16> { self.lock.retention_days().min(self.recorded.version_days) }

    pub(super) fn merged(&self, days: Option<u16>) -> Option<Self> {
        let Self { lock, recorded } = self;
        let current = lock.retention_days();
        let is_foreign = current != self.owned_days();
        let is_current = match days {
            None => !self.is_recorded(),
            Some(_) if is_foreign => current >= days,
            Some(_) => current == days && recorded.default_days == days,
        };
        (!is_current).then(|| Self {
            lock: match days {
                None if is_foreign => lock.clone(),
                None => ObjectLock { enabled: lock.enabled, ..ObjectLock::default() },
                Some(days) => ObjectLock { enabled: true, mode: lock.mode.clone().or(Some(ObjectLockRetentionMode::Governance)), days: Some(days.into()), event_hold_days: lock.event_hold_days },
            },
            recorded: RetentionRecord { default_days: days.filter(|_| !is_foreign), version_days: recorded.version_days.min(current).min(days), multipart_cutoff: None },
        })
    }

    fn owned_days(&self) -> Option<u16> {
        let is_plain = self.lock.mode == Some(ObjectLockRetentionMode::Governance) && self.lock.event_hold_days.is_none();
        self.lock.retention_days().filter(|days| is_plain && (self.recorded.version_days..=self.recorded.default_days).contains(&Some(*days)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub async fn has_object_lock(&self, bucket: &str) -> Result<bool, ProviderError> { Ok(self.capabilities.longest_retention_days.is_some() && ObjectLock::read(self, bucket).await?.enabled) }

    pub(crate) async fn retention(&self, bucket: &str) -> Result<Retention, ProviderError> {
        let (lock, marks) = futures::join!(ObjectLock::read(self, bucket), BTreeMap::<String, String>::read(self, bucket));
        Retention::read(self.provider, lock?, &marks?)
    }

    pub(super) async fn set_retention(&self, bucket: &str, days: Option<u16>) -> Result<(), ProviderError> {
        let current = self.retention(bucket).await?;
        let next = current.merged(days).map(|next| next.recorded);
        if let Some(next) = next {
            let claim = RetentionRecord { default_days: next.default_days.max(current.owned_days()), ..next };
            self.tag(bucket, &claim.marks()).await?;
            let locked = |lock: &ObjectLock| Retention { lock: lock.clone(), recorded: claim }.merged(days).map(|next| next.lock).filter(|next| next != lock);
            revise(self, bucket, |lock| Ok(locked(lock))).await?;
        }
        let held = self.hold_versions(bucket, days, next.unwrap_or(current.recorded), async |marks| self.tag(bucket, &marks).await).await;
        held.map_err(|error| if next.is_some() { error.unconfirmed() } else { error })
    }

    pub(super) async fn hold_versions<Marking: Future<Output = Result<(), ProviderError>>>(
        &self,
        bucket: &str,
        days: Option<u16>,
        recorded: RetentionRecord,
        mark: impl FnOnce(Vec<(String, Option<String>)>) -> Marking,
    ) -> Result<(), ProviderError> {
        let Some(days) = days.filter(|days| recorded.version_days < Some(*days)) else { return mark(recorded.marks()).await };
        let uploads = self.list_uploads(bucket, "").and_then(|upload| {
            let begun = upload.initiated.map(|begun| begun.secs()).zip(upload.key);
            ready(begun.ok_or_else(|| ProviderError::incomplete(self.provider, format_args!("an unfinished upload of {bucket}"))))
        });
        let earlier = uploads.try_filter(|(begun, _)| ready(recorded.multipart_cutoff.is_none_or(|until| *begun <= until)));
        let latest = earlier.try_fold(None, |latest, upload| ready(Ok(Ord::max(latest, Some(upload))))).await?;

        let period = SECONDS_PER_DAY.cast_signed() * i64::from(days);
        let holds = self.list_object_versions(bucket, "").try_filter_map(async |version| Ok(version.left())).map_ok(async |version| {
            let until = version.last_modified().and_then(|written| Timestamp::from_second(written.secs() + 1 + period).ok());
            let identified = version.key().zip(version.version_id().filter(|id| !id.is_empty())).zip(until);
            let ((key, id), until) = identified.ok_or_else(|| ProviderError::incomplete(self.provider, format_args!("an object version of {bucket}")))?;
            match (Object { version: Some(id), ..self.object(bucket, key) }).retain_until(until, ObjectLockRetentionMode::Governance).await {
                Err(error) if error.refusal() == Some(Refusal::Absent) => Ok(()),
                retained => retained,
            }
        });
        holds.try_buffer_unordered(self.limits.concurrency.get()).try_collect::<()>().await?;
        let Some((begun, key)) = latest else { return mark(RetentionRecord { version_days: Some(days), multipart_cutoff: None, ..recorded }.marks()).await };
        mark(RetentionRecord { multipart_cutoff: recorded.multipart_cutoff.or(Some(begun)), ..recorded }.marks()).await?;
        Err(self.provider.refuse(format_args!("{bucket}/{key}"), Refusal::State("an upload of it began before the retention rule and escapes it. Finish or abort the upload first")))
    }
}
