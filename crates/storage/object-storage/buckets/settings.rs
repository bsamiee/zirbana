use core::fmt;
use std::{collections::BTreeSet, error::Report};

use aws_sdk_s3::types::{BucketVersioningStatus, CorsRule, DefaultRetention, ObjectLockRetentionMode, PublicAccessBlockConfiguration};
use itertools::Itertools;
use serde::{Serialize, Serializer};

use super::access::Access;
use super::lifecycle::expiration_days;
use super::retention::ObjectLock;
use super::{Bucket, Reading};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BucketSettings<'bucket> {
    pub versioning: Option<&'bucket str>,
    pub public: Option<bool>,
    pub expiration_days: Option<BTreeSet<u32>>,
    pub origins: Option<BTreeSet<&'bucket str>>,
    pub object_lock: Option<ObjectLockSettings<'bucket>>,
    pub public_access_block: Option<PublicAccessBlock>,
    pub encryption: Option<&'bucket BTreeSet<String>>,
    pub unresolved: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ObjectLockSettings<'bucket> {
    pub enabled: bool,
    pub mode: Option<&'bucket str>,
    pub days: Option<i32>,
    pub years: Option<i32>,
    pub event_hold_days: Option<i32>,
    pub event_hold_years: Option<i32>,
}

impl<'bucket> From<&'bucket ObjectLock> for ObjectLockSettings<'bucket> {
    fn from(lock: &'bucket ObjectLock) -> Self {
        let retention = lock.default_retention.as_ref();
        let event_hold = retention.and_then(DefaultRetention::default_event_hold);
        Self {
            enabled: true,
            mode: retention.and_then(DefaultRetention::mode).map(ObjectLockRetentionMode::as_str),
            days: retention.and_then(DefaultRetention::days),
            years: retention.and_then(DefaultRetention::years),
            event_hold_days: event_hold.and_then(|hold| hold.days),
            event_hold_years: event_hold.and_then(|hold| hold.years),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PublicAccessBlock {
    #[serde(flatten)]
    pub acls: AclBlock,
    pub block_public_policy: bool,
    pub restrict_public_buckets: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AclBlock {
    pub block_public_acls: bool,
    pub ignore_public_acls: bool,
}

impl From<&PublicAccessBlockConfiguration> for PublicAccessBlock {
    fn from(block: &PublicAccessBlockConfiguration) -> Self {
        Self {
            acls: AclBlock { block_public_acls: block.block_public_acls.unwrap_or_default(), ignore_public_acls: block.ignore_public_acls.unwrap_or_default() },
            block_public_policy: block.block_public_policy.unwrap_or_default(),
            restrict_public_buckets: block.restrict_public_buckets.unwrap_or_default(),
        }
    }
}

impl fmt::Display for BucketSettings<'_> {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { versioning, public, expiration_days, origins, object_lock, unresolved, .. } = self;
        line.write_str("accessible")?;
        versioning.iter().try_for_each(|status| write!(line, ", versioning {status}"))?;
        public.iter().try_for_each(|public| write!(line, ", public {public}"))?;
        expiration_days.iter().filter(|days| !days.is_empty()).try_for_each(|days| write!(line, ", expires after [{}] days", days.iter().format(", ")))?;
        origins.iter().filter(|origins| !origins.is_empty()).try_for_each(|origins| write!(line, ", answers pages of [{}]", origins.iter().format(", ")))?;
        object_lock.iter().try_for_each(|lock| write!(line, ", object lock {}", lock.enabled))?;
        unresolved.iter().try_for_each(|note| write!(line, "\n  unresolved: {note}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Bucket {
    #[must_use]
    pub fn settings(&self) -> BucketSettings<'_> {
        let Self { access, public_access_block, versioning, lifecycle, cors, object_lock, retention, encryption } = self;
        let failures = [access.failure(), public_access_block.failure(), versioning.failure(), lifecycle.failure(), cors.failure(), object_lock.failure(), retention.failure(), encryption.failure()];
        let unread = failures.into_iter().flatten().map(|error| Report::new(error).to_string());
        let (expiration_days, unscoped) = lifecycle.known().map(|rules| expiration_days(rules)).unzip();
        BucketSettings {
            versioning: versioning.known().map(|status| status.as_ref().map_or("Unversioned", BucketVersioningStatus::as_str)),
            public: self.is_public(),
            expiration_days,
            origins: cors.known().map(|rules| rules.iter().flat_map(CorsRule::allowed_origins).map(String::as_str).collect()),
            object_lock: object_lock.known().map(|lock| lock.as_ref().map_or_default(ObjectLockSettings::from)),
            public_access_block: public_access_block.known().map(|block| block.as_ref().map_or_default(PublicAccessBlock::from)),
            encryption: encryption.known(),
            unresolved: unread.chain(unscoped.into_iter().flatten().map(str::to_owned)).collect(),
        }
    }

    fn is_public(&self) -> Option<bool> {
        let access = self.access.known()?;
        match &self.public_access_block {
            Reading::Unread(_) if matches!(access, Access::Policy(_)) && access.is_public() => None,
            Reading::Known(Some(block)) if block.restrict_public_buckets == Some(true) => Some(false),
            Reading::Known(_) | Reading::Unsupported | Reading::Unread(_) => Some(access.is_public()),
        }
    }
}

impl fmt::Display for Bucket {
    fn fmt(&self, line: &mut fmt::Formatter<'_>) -> fmt::Result { fmt::Display::fmt(&self.settings(), line) }
}

impl Serialize for Bucket {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        self.settings().serialize(serializer)
    }
}
