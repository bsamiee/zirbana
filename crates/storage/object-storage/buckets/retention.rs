use core::{future::ready, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use aws_sdk_s3::primitives::DateTime;
use aws_sdk_s3::types::{DefaultRetention, ObjectLockConfiguration, ObjectLockEnabled, ObjectLockRetentionMode, ObjectLockRule, Tag};
use futures::TryStreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::{DisplayFromStr, serde_as};
use zirbana_accounts::{Provider, ProviderError, Refusal};

use super::{Setting, pairs, revise};
use crate::s3::ObjectStorage;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ObjectLock {
    pub(super) default_retention: Option<DefaultRetention>,
}

struct Rule<'lock> {
    retention: &'lock DefaultRetention,
    days: u16,
    is_owned: bool,
}

#[serde_as]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RetentionState {
    #[serde(rename = "object-lock-default-days")]
    #[serde_as(as = "Option<DisplayFromStr>")]
    pub(crate) default_days: Option<u16>,
    #[serde(rename = "object-lock-retained-days")]
    #[serde_as(as = "Option<DisplayFromStr>")]
    pub(super) version_days: Option<u16>,
    #[serde(rename = "object-lock-uploads-until")]
    #[serde_as(as = "Option<DisplayFromStr>")]
    multipart_cutoff: Option<i64>,
}

impl RetentionState {
    pub(super) const fn active(days: Option<u16>) -> Self { Self { default_days: days, version_days: days, multipart_cutoff: None } }

    pub(super) fn read<'mark>(provider: Provider, marks: impl IntoIterator<Item = (&'mark str, &'mark str)>) -> Result<Self, ProviderError> { provider.decode(marks.into_iter().collect::<Value>()) }

    pub(super) fn marks(self) -> BTreeMap<String, Option<String>> {
        let recorded = json!(self);
        recorded.as_object().into_iter().flatten().map(|(key, mark)| (key.clone(), mark.as_str().map(str::to_owned))).collect()
    }

    fn rule(self, lock: Option<&ObjectLock>) -> Option<Rule<'_>> {
        let retention = lock?.default_retention.as_ref().filter(|retention| retention.mode().is_some() || retention.default_event_hold().is_some())?;
        let days = retention.days().max(retention.years().map(|years| years.saturating_mul(365))).map_or(0, |days| u16::try_from(days).unwrap_or(u16::MAX));
        let is_ours = retention.mode() == Some(&ObjectLockRetentionMode::Governance) && retention.days().is_some() && retention.default_event_hold().is_none();
        Some(Rule { retention, days, is_owned: is_ours && (self.version_days..=self.default_days).contains(&Some(days)) })
    }

    pub(super) fn next(self, lock: Option<&ObjectLock>, days: Option<u16>) -> Option<(Option<DefaultRetention>, Self)> {
        let rule = self.rule(lock);
        let is_settled = match (days, &rule) {
            (None, _) => self == Self::default(),
            (Some(days), Some(rule)) if rule.is_owned => rule.days == days && self.default_days == Some(days),
            (Some(days), Some(rule)) => rule.days >= days,
            (Some(_), None) => false,
        };
        (!is_settled).then(|| {
            let foreign = rule.as_ref().filter(|rule| !rule.is_owned);
            let retention = match days {
                Some(days) => Some(with_days(rule.as_ref().map(|rule| rule.retention), days)),
                None => foreign.map(|rule| rule.retention.clone()),
            };
            let version_days = self.version_days.min(rule.as_ref().map(|rule| rule.days)).min(days);
            (retention, Self { default_days: days.filter(|_| foreign.is_none()), version_days, multipart_cutoff: None })
        })
    }
}

#[derive(Debug)]
pub(super) enum Backfill {
    Complete { days: u16 },
    Escaped { key: String, begun: i64 },
}

impl Backfill {
    pub(super) fn recorded(&self, state: RetentionState) -> RetentionState {
        match self {
            Self::Complete { days } => RetentionState { version_days: Some(*days), multipart_cutoff: None, ..state },
            Self::Escaped { begun, .. } => RetentionState { multipart_cutoff: state.multipart_cutoff.or(Some(*begun)), ..state },
        }
    }

    pub(super) fn outcome(self, provider: Provider, bucket: &str) -> Result<(), ProviderError> {
        match self {
            Self::Complete { .. } => Ok(()),
            Self::Escaped { key, .. } => {
                let refusal = Refusal::State("an upload of it began before the retention rule and escapes it. Finish or abort the upload first");
                Err(provider.refuse(format_args!("{bucket}/{key}"), refusal))
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn with_days(current: Option<&DefaultRetention>, days: u16) -> DefaultRetention {
    let mut retention = current.cloned().unwrap_or_else(|| DefaultRetention::builder().build());
    retention.mode = retention.mode.or(Some(ObjectLockRetentionMode::Governance));
    retention.days = Some(i32::from(days));
    retention.years = None;
    retention
}

impl Setting<ObjectStorage> for Option<ObjectLock> {
    async fn read(store: &ObjectStorage, bucket: &str) -> Result<Self, ProviderError> {
        let answer = store.read("read the bucket's object lock", store.s3.get_object_lock_configuration().bucket(bucket).send()).await?;
        let enabled = answer.and_then(|answer| answer.object_lock_configuration).filter(|lock| lock.object_lock_enabled == Some(ObjectLockEnabled::Enabled));
        Ok(enabled.map(|lock| ObjectLock { default_retention: lock.rule.and_then(|rule| rule.default_retention) }))
    }

    async fn write(self, store: &ObjectStorage, bucket: &str) -> Result<(), ProviderError> {
        let rule = self.and_then(|lock| lock.default_retention).map(|retention| ObjectLockRule::builder().default_retention(retention).build());
        let enabled = ObjectLockConfiguration::builder().object_lock_enabled(ObjectLockEnabled::Enabled).set_rule(rule).build();
        store.write("write the bucket's object lock", store.s3.put_object_lock_configuration().bucket(bucket).object_lock_configuration(enabled).send()).await
    }
}

impl ObjectStorage {
    pub async fn has_object_lock(&self, bucket: &str) -> Result<bool, ProviderError> {
        Ok(self.capabilities.longest_retention_days.is_some() && Option::<ObjectLock>::read(self, bucket).await?.is_some())
    }

    pub(crate) async fn retention(&self, bucket: &str) -> Result<RetentionState, ProviderError> { RetentionState::read(self.provider, pairs(&Vec::<Tag>::read(self, bucket).await?)) }

    pub(super) async fn set_default_retention(&self, bucket: &str, days: Option<u16>) -> Result<(), ProviderError> {
        let (lock, recorded) = futures::join!(Option::<ObjectLock>::read(self, bucket), self.retention(bucket));
        let (lock, recorded) = (lock?, recorded?);
        let Some((_, next)) = recorded.next(lock.as_ref(), days) else { return Ok(()) };
        let owned = recorded.rule(lock.as_ref()).filter(|rule| rule.is_owned).map(|rule| rule.days);
        let claim = RetentionState { default_days: next.default_days.max(owned), ..next };
        if claim != recorded {
            self.record_retention(bucket, |_| claim).await?;
        }
        let merged = |current: &Option<ObjectLock>| {
            let retained = current.as_ref().and_then(|current| current.default_retention.as_ref());
            let changed = claim.next(current.as_ref(), days).filter(|(retention, _)| retention.as_ref() != retained);
            Ok(changed.map(|(default_retention, _)| Some(ObjectLock { default_retention })))
        };
        revise(self, bucket, merged).await?;
        if claim == next { Ok(()) } else { self.record_retention(bucket, |_| next).await.map_err(ProviderError::unconfirmed) }
    }

    async fn record_retention(&self, bucket: &str, next: impl Fn(RetentionState) -> RetentionState) -> Result<(), ProviderError> {
        let unreadable = Refusal::Invalid("the retention recorded with it is unreadable");
        self.tag(bucket, |tags| RetentionState::read(self.provider, pairs(tags)).map(|recorded| next(recorded).marks()).map_err(|_| unreadable)).await
    }

    pub(super) async fn extend_retention(&self, bucket: &str, days: u16) -> Result<(), ProviderError> {
        let backfill = self.backfill_retention(bucket, days, self.retention(bucket).await?).await?;
        self.record_retention(bucket, |recorded| backfill.recorded(recorded)).await?;
        backfill.outcome(self.provider, bucket)
    }

    pub(super) async fn backfill_retention(&self, bucket: &str, days: u16, recorded: RetentionState) -> Result<Backfill, ProviderError> {
        let uploads = self.list_uploads(bucket, "").and_then(|upload| {
            let begun = upload.key.zip(upload.initiated.map(|begun| begun.secs()));
            ready(begun.ok_or_else(|| ProviderError::incomplete(self.provider, format_args!("an unfinished upload of {bucket}"))))
        });
        let latest = uploads
            .try_filter(|(_, begun)| ready(recorded.multipart_cutoff.is_none_or(|until| *begun <= until)))
            .try_fold(None, |latest, upload| ready(Ok(Option::into_iter(latest).chain([upload]).max_by_key(|(_, begun)| *begun))))
            .await?;
        self.hold_versions(bucket, days).await?;
        Ok(latest.map_or(Backfill::Complete { days }, |(key, begun)| Backfill::Escaped { key, begun }))
    }

    async fn hold_versions(&self, bucket: &str, days: u16) -> Result<(), ProviderError> {
        const CONCURRENT_HOLDS: NonZero<usize> = NonZero::new(64).unwrap();
        let holds = self.list_object_versions(bucket, "").try_filter_map(async |version| Ok(version.left())).map_ok(async |version| {
            let identified = version.key().zip(version.version_id().filter(|id| !id.is_empty())).zip(version.last_modified());
            let ((key, id), written) = identified.ok_or_else(|| ProviderError::incomplete(self.provider, format_args!("an object version of {bucket}")))?;
            let until = DateTime::from_secs(written.secs() + 1 + Duration::from_hours(24).as_secs().cast_signed() * i64::from(days));
            match self.retain_until(bucket, key, id, until, &ObjectLockRetentionMode::Governance).await {
                Err(error) if error.refusal() == Some(Refusal::Absent) => Ok(()),
                retained => retained,
            }
        });
        holds.try_buffer_unordered(CONCURRENT_HOLDS.get()).try_collect().await
    }
}
