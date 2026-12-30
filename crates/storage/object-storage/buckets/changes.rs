use core::iter;
use std::collections::BTreeSet;

use aws_sdk_s3::types::BucketVersioningStatus;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use validated::Validated;
use zirbana_accounts::{Difference, Provider, ProviderError, Refusal};

use super::access::{Access, merge_public_acls};
use super::cors::merge_browser_rule;
use super::lifecycle::{Expiration, is_released};
use super::{Bucket, BucketSpec, Reading, Versions};
use crate::capabilities::Capabilities;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BucketChange {
    SetPublic(bool),
    IgnorePublicAcls,
    PutVersioning(BucketVersioningStatus),
    PutObjectLock { retention_days: Option<u16> },
    RetainVersions { days: u16 },
    Expire(Expiration),
    AllowOrigins(BTreeSet<String>),
}

impl BucketChange {
    #[cfg(feature = "servers")]
    pub(crate) fn deletes_objects(&self, bucket: &Bucket) -> bool {
        match self {
            Self::Expire(Expiration { days: Some(days), .. }) => bucket.settings().expiration_days.into_iter().flatten().all(|current| u32::from(days.get()) < current),
            Self::PutObjectLock { retention_days: None } => true,
            Self::SetPublic(_) | Self::IgnorePublicAcls | Self::PutVersioning(_) | Self::PutObjectLock { .. } | Self::RetainVersions { .. } | Self::Expire(_) | Self::AllowOrigins(_) => false,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Bucket {
    pub(crate) fn difference(&self, change: &BucketChange) -> Difference {
        let (settings, retention) = (self.settings(), self.retention.known());
        match change {
            BucketChange::SetPublic(public) => Difference::new("public", public, settings.public),
            BucketChange::IgnorePublicAcls => Difference::new("ignorePublicAcls", true, settings.public_access_block.map(|block| block.acls.ignore_public_acls)),
            BucketChange::PutVersioning(status) => Difference::new("versioning", status.as_str(), settings.versioning),
            BucketChange::PutObjectLock { retention_days } => Difference::new("objectLock", retention_days, retention.and_then(|state| state.default_days)),
            BucketChange::RetainVersions { days } => Difference::new("retainedDays", days, retention.and_then(|state| state.version_days)),
            BucketChange::Expire(expiration) => Difference::new("expirationDays", expiration.days, settings.expiration_days),
            BucketChange::AllowOrigins(origins) => Difference::new("origins", origins, settings.origins),
        }
    }

    pub(crate) fn changes(&self, name: &str, spec: Option<&BucketSpec>, provider: Provider, capabilities: Capabilities) -> Result<Vec<BucketChange>, NEVec<ProviderError>> {
        let access = self.access_changes(name, spec).map_err(|refusal| match self.access.known() {
            Some(Access::Served(domain)) => provider.refuse(format_args!("{name} at {domain}"), refusal),
            _ => provider.refuse(name, refusal),
        });
        let settings = self.setting_changes(spec, capabilities).map_err(|refusal| provider.refuse(name, refusal));
        Validated::from(access).map2(settings.into(), |access, settings| iter::chain(access.into_iter().flatten(), settings).collect()).ok()
    }

    fn access_changes(&self, name: &str, spec: Option<&BucketSpec>) -> Result<[Option<BucketChange>; 2], Refusal> {
        let desired = spec.map(|spec| spec.public);
        let access = if desired == Some(true) { Some(self.access.required()?) } else { self.access.supported()? };
        let block = match (spec, access) {
            (Some(_), Some(Access::Policy(_))) => self.public_access_block.supported()?,
            (Some(_), Some(Access::Switch(_) | Access::Served(_)) | None) => None,
            (None, _) => self.public_access_block.known(),
        };
        let is_changed = access.map(|access| access.is_changed(name, desired, block.and_then(Option::as_ref))).transpose()?;
        let switched = is_changed.unwrap_or_default().then_some(BucketChange::SetPublic(desired.unwrap_or_default()));
        Ok([switched, spec.and(block).and_then(|block| merge_public_acls(block.as_ref())).map(|_| BucketChange::IgnorePublicAcls)])
    }

    fn setting_changes(&self, spec: Option<&BucketSpec>, capabilities: Capabilities) -> Result<Vec<BucketChange>, Refusal> {
        let undeclared = BucketSpec::default();
        let desired = spec.unwrap_or(&undeclared);
        desired.admitted(capabilities)?;
        let days = desired.expiration_days;
        let retention_days = capabilities.longest_retention_days.filter(|_| desired.versions == Versions::Locked).map(|longest| days.map_or(longest, |days| days.get().min(longest)));
        let lock = self.object_lock.required_for(retention_days)?;
        let retention = self.retention.required_for(retention_days)?;
        let lifecycle = self.lifecycle.required_by(spec, days)?;
        let cors = self.cors.required_by(spec, desired.origins.first())?;
        let is_locked = matches!(lock, Some(Some(_)));

        let (status, versioning) = match desired.versions {
            Versions::Unchanged => (self.versioning.known(), None),
            Versions::Enabled => (Some(self.versioning.required()?), Some(BucketVersioningStatus::Enabled)),
            Versions::Suspended if is_locked => return Err(Refusal::State("its object lock keeps every version")),
            Versions::Suspended => self.versioning.required().map(|status| (Some(status), status.as_ref().map(|_| BucketVersioningStatus::Suspended)))?,
            Versions::Locked if is_locked => (self.versioning.known(), Some(BucketVersioningStatus::Enabled)),
            Versions::Locked => (self.versioning.supported()?, Some(BucketVersioningStatus::Enabled)),
        };
        let has_versions = status.map_or(!matches!(self.versioning, Reading::Unsupported), |status| status.is_some() || versioning.is_some());
        let switched = versioning.filter(|desired| status.is_some_and(|status| status.as_ref() != Some(desired))).map(BucketChange::PutVersioning);

        let was_locked = retention.is_some_and(|retention| retention.default_days.is_some()) || lifecycle.is_some_and(|rules| is_released(rules));
        let is_unlocked = spec.is_some() && desired.versions == Versions::Unchanged && was_locked;
        let expiration = Expiration { days, replaced_days: is_unlocked.then_some(Expiration::RELEASED_DAYS).or(days).filter(|_| has_versions) };
        let expired = lifecycle.map(|rules| expiration.merge(rules)).transpose()?.flatten().map(|_| BucketChange::Expire(expiration));
        let allowed = cors.map(|rules| merge_browser_rule(rules, &desired.origins)).transpose()?.flatten().map(|_| BucketChange::AllowOrigins(desired.origins.clone()));

        let protection = lock.zip(retention).filter(|_| spec.is_some()).map(|(lock, retention)| {
            let next = retention.next(lock.as_ref(), retention_days).map(|(_, next)| next);
            let version_days = next.unwrap_or(*retention).version_days;
            let locked = next.map(|_| BucketChange::PutObjectLock { retention_days });
            [locked, retention_days.filter(|days| version_days < Some(*days)).map(|days| BucketChange::RetainVersions { days })]
        });
        Ok([switched, expired, allowed].into_iter().chain(protection.into_iter().flatten()).flatten().collect())
    }

    pub(super) fn desired_changes(&self, name: &str, spec: &BucketSpec, provider: Provider, capabilities: Capabilities) -> Result<Vec<BucketChange>, ProviderError> {
        self.changes(name, Some(spec), provider, capabilities).map_err(|refused| refused.into_nonempty_iter().next().0)
    }
}
