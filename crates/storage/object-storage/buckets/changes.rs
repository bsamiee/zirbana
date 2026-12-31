use core::{iter, num::NonZero};
use std::collections::BTreeSet;

use aws_sdk_s3::types::BucketVersioningStatus;
use serde::Serialize;
use zirbana_accounts::aws_sdk::policies::Policy;
use zirbana_accounts::{Difference, ProviderError, Refusal, Status};

use super::access::{CONTESTED, PublicAccess, PublicAccessBlock, merge_block, merge_public_read};
use super::rules::{Expiration, Lifecycle, merge_browser_rule};
use super::{Bucket, BucketSpec, Versions};
use crate::capabilities::Capabilities;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Change {
    pub difference: Difference,
    pub deletes_objects: bool,
    pub(crate) setting: Setting,
}

impl Change {
    fn new(field: &'static str, desired: impl Serialize, observed: impl Serialize, setting: Setting) -> Self {
        Self { difference: Difference::new(field, desired, observed), deletes_objects: false, setting }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Setting {
    PublicAccessBlock(bool),
    Public(bool),
    Versioning(BucketVersioningStatus),
    Expiration(Expiration),
    Origins(BTreeSet<String>),
    Retention(Option<u16>),
}

#[derive(Clone, Copy)]
enum Need {
    Optional,
    Read,
    Support,
}

impl Need {
    fn read<T>(self, setting: &Result<T, ProviderError>) -> Result<Option<&T>, Refusal> {
        match (self, setting) {
            (_, Ok(setting)) => Ok(Some(setting)),
            (Self::Support, Err(error)) if error.status() == Status::Unsupported => Err(Refusal::Unsupported("the store has no such setting")),
            (Self::Read | Self::Support, Err(error)) if error.status() != Status::Unsupported => Err(Refusal::State("a setting of the bucket was not read")),
            (Self::Optional | Self::Read | Self::Support, Err(_)) => Ok(None),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Bucket {
    pub(crate) fn changes(&self, name: &str, spec: Option<&BucketSpec>, capabilities: Capabilities) -> Result<Vec<Change>, Refusal> {
        let (settings, nothing) = (self.settings(), BucketSpec::default());
        let desired = spec.unwrap_or(&nothing);
        let retention_days = desired.retention_days(capabilities)?;
        let (public, undeclared) = (desired.public, if spec.is_some() { Need::Optional } else { Need::Read });

        let access = if public { Need::Support } else { Need::Read };
        let is_switched = match access.read(&self.access)? {
            Some(PublicAccess::Served(_)) if spec.is_some() && !public => return Err(Refusal::State("the custom domain serves it to everyone. Disable the domain first")),
            Some(PublicAccess::Served(_)) | None => false,
            Some(PublicAccess::Switch(is_public)) => *is_public != public,
            Some(PublicAccess::Policy(policy)) => {
                let merged = merge_public_read(policy.as_ref(), name, public)?;
                let is_open = merged.as_ref().or(policy.as_ref()).is_some_and(Policy::admits_everyone);
                (spec.is_none() || is_open == public).ok_or(CONTESTED)?;
                merged.is_some()
            }
        };
        let switched = is_switched.then(|| Change::new("public", public, settings.public, Setting::Public(public)));
        let block = spec.map(|_| Need::Read.read(&self.public_access_block)).transpose()?.flatten();
        let blocked = block.and_then(|block| {
            let merged = merge_block(block.as_ref(), public)?;
            Some(Change::new("publicAccessBlock", PublicAccessBlock::among(Some(&merged)), &settings.public_access_block, Setting::PublicAccessBlock(public)))
        });

        let retention = retention_days.map_or(Need::Optional, |_| Need::Support).read(&self.retention)?;
        let (need, status) = match desired.versions {
            Versions::Unchanged => (Need::Optional, None),
            Versions::Suspended if retention.is_some_and(|retention| retention.lock.enabled) => return Err(Refusal::State("its object lock keeps every version")),
            Versions::Suspended => (Need::Support, Some(BucketVersioningStatus::Suspended)),
            Versions::Enabled => (Need::Support, Some(BucketVersioningStatus::Enabled)),
            Versions::Locked => (Need::Read, Some(BucketVersioningStatus::Enabled)),
        };
        let current = need.read(&self.versioning)?;
        let status = status.filter(|status| current.is_some_and(|current| current.as_ref().unwrap_or(&BucketVersioningStatus::Suspended) != status));
        let has_versions = match &self.versioning {
            Ok(current) => current.is_some() || status.is_some(),
            Err(error) => error.status() != Status::Unsupported,
        };
        let versioned = status.map(|status| Change::new("versioning", status.as_str(), settings.versioning, Setting::Versioning(status.clone())));

        let lifecycle = desired.expiration_days.map_or(undeclared, |_| Need::Support).read(&self.lifecycle)?;
        let managed = lifecycle.and_then(Lifecycle::managed);
        let was_locked = retention.is_some_and(|retention| retention.recorded.default_days.is_some()) || managed.is_some_and(Expiration::is_release);
        let released_days = (spec.is_some() && desired.versions == Versions::Unchanged && was_locked).then_some(Expiration::RELEASED_DAYS);
        let days = desired.expiration_days.map(NonZero::<i32>::from);
        let replaced_days = released_days.or(days).filter(|_| has_versions);
        let unfinished_days = desired.unfinished_upload_days.or(days.or(replaced_days).map(|_| BucketSpec::UNFINISHED_UPLOAD_DAYS)).map(NonZero::from);
        let expiration = Expiration { days, replaced_days, unfinished_days };
        let is_expiring = lifecycle.map(|lifecycle| expiration.merge(lifecycle)).transpose()?.flatten().is_some();
        let is_shortened = desired.expiration_days.is_some_and(|days| settings.expiration_days.iter().flatten().all(|current| u32::from(days.get()) < *current));
        let expiring = is_expiring.then(|| {
            if iter::chain([expiration], managed).any(Expiration::is_for_objects) {
                Change { deletes_objects: is_shortened, ..Change::new("expirationDays", desired.expiration_days, &settings.expiration_days, Setting::Expiration(expiration)) }
            } else {
                Change::new("unfinishedUploadDays", unfinished_days, managed.and_then(|managed| managed.unfinished_days), Setting::Expiration(expiration))
            }
        });

        let rules = desired.origins.first().map_or(undeclared, |_| Need::Support).read(&self.cors)?;
        let is_answering = rules.map(|rules| merge_browser_rule(rules, &desired.origins)).transpose()?.flatten().is_some();
        let answering = is_answering.then(|| Change::new("origins", &desired.origins, &settings.origins, Setting::Origins(desired.origins.clone())));

        let locked = retention
            .filter(|retention| spec.is_some() && !retention.is_settled(retention_days))
            .map(|retention| Change { deletes_objects: retention_days.is_none(), ..Change::new("objectLock", retention_days, retention.held_days(), Setting::Retention(retention_days)) });
        Ok([blocked, switched, versioned, expiring, answering, locked].into_iter().flatten().collect())
    }
}
