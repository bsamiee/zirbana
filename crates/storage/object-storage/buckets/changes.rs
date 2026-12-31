use core::iter;
use std::collections::BTreeSet;

use aws_sdk_s3::types::BucketVersioningStatus;
use serde::Serialize;
use zirbana_accounts::{Difference, Refusal};

use super::rules::{Expiration, Lifecycle, merge_browser_rule};
use super::settings::BucketSettings;
use super::{Bucket, BucketSpec, Need, Reading, Versions};
use crate::capabilities::Capabilities;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Change {
    pub difference: Difference,
    pub deletes_objects: bool,
    pub(crate) setting: Setting,
}

impl Change {
    pub(super) fn new(field: &'static str, desired: impl Serialize, observed: impl Serialize, setting: Setting) -> Self {
        Self { difference: Difference::new(field, desired, observed), deletes_objects: false, setting }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Setting {
    Public(bool),
    IgnoredAcls,
    Versioning(BucketVersioningStatus),
    Expiration(Expiration),
    Origins(BTreeSet<String>),
    Retention(Option<u16>),
    RetainedVersions(u16),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Bucket {
    pub(crate) fn changes(&self, name: &str, spec: Option<&BucketSpec>, capabilities: Capabilities) -> Result<Vec<Change>, Refusal> {
        let settings = self.settings();
        Ok(iter::chain(self.access_changes(name, spec, &settings)?, self.setting_changes(spec, capabilities, &settings)?).flatten().collect())
    }

    fn setting_changes(&self, spec: Option<&BucketSpec>, capabilities: Capabilities, settings: &BucketSettings<'_>) -> Result<[Option<Change>; 5], Refusal> {
        let undeclared = BucketSpec::default();
        let desired = spec.unwrap_or(&undeclared);
        desired.admitted(capabilities)?;
        let days = desired.expiration_days;
        let retention_days = capabilities.longest_retention_days.filter(|_| desired.versions == Versions::Locked).map(|longest| days.map_or(longest, |days| days.get().min(longest)));
        let needed = |is_desired: bool| if is_desired { Need::Support } else { Need::Optional };
        let managed = |is_desired: bool| if spec.is_none() { Need::Read } else { needed(is_desired) };
        let lock = self.object_lock.read(needed(retention_days.is_some()))?;
        let retention = self.retention.read(needed(retention_days.is_some()))?;
        let lifecycle = self.lifecycle.read(managed(days.is_some()))?;
        let cors = self.cors.read(managed(!desired.origins.is_empty()))?;

        let (need, status) = match (desired.versions, matches!(lock, Some(Some(_)))) {
            (Versions::Unchanged, _) => (Need::Optional, None),
            (Versions::Enabled, _) => (Need::Support, Some(BucketVersioningStatus::Enabled)),
            (Versions::Suspended, true) => return Err(Refusal::State("its object lock keeps every version")),
            (Versions::Suspended, false) => (Need::Support, Some(BucketVersioningStatus::Suspended)),
            (Versions::Locked, true) => (Need::Optional, Some(BucketVersioningStatus::Enabled)),
            (Versions::Locked, false) => (Need::Read, Some(BucketVersioningStatus::Enabled)),
        };
        let current = self.versioning.read(need)?;
        let status = status.filter(|status| *status != BucketVersioningStatus::Suspended || current.is_some_and(Option::is_some));
        let has_versions = current.map_or(!matches!(self.versioning, Reading::Unsupported), |current| current.is_some() || status.is_some());
        let versioning = status.filter(|status| current.is_some_and(|current| current.as_ref() != Some(status)));

        let was_locked = retention.is_some_and(|retention| retention.default_days.is_some()) || lifecycle.is_some_and(Lifecycle::is_released);
        let is_unlocked = spec.is_some() && desired.versions == Versions::Unchanged && was_locked;
        let replaced_days = is_unlocked.then_some(Expiration::RELEASED_DAYS).or(days).filter(|_| has_versions);
        let unfinished_days = desired.unfinished_upload_days.or(days.or(replaced_days).map(|_| BucketSpec::UNFINISHED_UPLOAD_DAYS));
        let expiration = Expiration { days, replaced_days, unfinished_days };
        let is_expiring = lifecycle.map(|lifecycle| expiration.merge(lifecycle)).transpose()?.flatten().is_some();
        let is_shortened = days.is_some_and(|days| settings.expiration_days.iter().flatten().all(|current| u32::from(days.get()) < *current));
        let expiring = || {
            let setting = Setting::Expiration(expiration);
            if expiration.is_for_objects() || lifecycle.is_some_and(Lifecycle::is_for_objects) {
                Change { deletes_objects: is_shortened, ..Change::new("expirationDays", days, &settings.expiration_days, setting) }
            } else {
                Change::new("unfinishedUploadDays", unfinished_days, lifecycle.and_then(Lifecycle::unfinished_days), setting)
            }
        };
        let is_answering = cors.map(|rules| merge_browser_rule(rules, &desired.origins)).transpose()?.flatten().is_some();

        let recorded = retention.zip(lock).filter(|_| spec.is_some());
        let next = recorded.and_then(|(retention, lock)| retention.next(lock.as_ref(), retention_days)).map(|(_, next)| next);
        let retained = next.or(recorded.map(|(retention, _)| *retention)).zip(retention_days).filter(|(state, days)| state.version_days < Some(*days));
        let [default_days, version_days] = [retention.and_then(|state| state.default_days), retention.and_then(|state| state.version_days)];
        Ok([
            versioning.map(|status| Change::new("versioning", status.as_str(), settings.versioning, Setting::Versioning(status.clone()))),
            is_expiring.then(expiring),
            is_answering.then(|| Change::new("origins", &desired.origins, &settings.origins, Setting::Origins(desired.origins.clone()))),
            next.map(|_| Change { deletes_objects: retention_days.is_none(), ..Change::new("objectLock", retention_days, default_days, Setting::Retention(retention_days)) }),
            retained.map(|(_, days)| Change::new("retainedDays", days, version_days, Setting::RetainedVersions(days))),
        ])
    }
}
