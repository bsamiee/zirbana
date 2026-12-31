use core::fmt;
use std::{collections::BTreeSet, error::Report};

use aws_sdk_s3::types::{BucketVersioningStatus, CorsRule};
use itertools::Itertools;
use serde::{Serialize, Serializer};
use zirbana_accounts::{Status, aws_sdk::policies::Policy};

use super::Bucket;
use super::access::{PublicAccess, PublicAccessBlock};
use super::retention::ObjectLock;
use super::rules::Lifecycle;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BucketSettings<'bucket> {
    pub versioning: Option<&'bucket str>,
    pub public: Option<bool>,
    pub expiration_days: Option<BTreeSet<u32>>,
    pub origins: Option<BTreeSet<&'bucket str>>,
    pub object_lock: Option<&'bucket ObjectLock>,
    pub public_access_block: Option<BTreeSet<PublicAccessBlock>>,
    pub encryption: Option<&'bucket BTreeSet<String>>,
    pub unresolved: Vec<String>,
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
    pub fn settings(&self) -> BucketSettings<'_> {
        let Self { access, public_access_block, versioning, lifecycle, cors, retention, encryption } = self;
        let failures =
            [access.as_ref().err(), public_access_block.as_ref().err(), versioning.as_ref().err(), lifecycle.as_ref().err(), cors.as_ref().err(), retention.as_ref().err(), encryption.as_ref().err()];
        let unread = failures.into_iter().flatten().filter(|error| error.status() != Status::Unsupported).map(|error| Report::new(error).to_string());
        let (expiration_days, unscoped) = lifecycle.as_ref().ok().map(Lifecycle::expiration_days).unzip();
        BucketSettings {
            versioning: versioning.as_ref().ok().map(|status| status.as_ref().map_or("Unversioned", BucketVersioningStatus::as_str)),
            public: self.is_public(),
            expiration_days,
            origins: cors.as_ref().ok().map(|rules| rules.iter().flat_map(CorsRule::allowed_origins).map(String::as_str).collect()),
            object_lock: retention.as_ref().ok().map(|retention| &retention.lock),
            public_access_block: public_access_block.as_ref().ok().map(|block| PublicAccessBlock::among(block.as_ref())),
            encryption: encryption.as_ref().ok(),
            unresolved: unread.chain(unscoped.into_iter().flatten().map(str::to_owned)).collect(),
        }
    }

    fn is_public(&self) -> Option<bool> {
        let admits_everyone = match self.access.as_ref().ok()? {
            PublicAccess::Switch(is_public) => return Some(*is_public),
            PublicAccess::Served(_) => return Some(true),
            PublicAccess::Policy(policy) => policy.as_ref().is_some_and(Policy::admits_everyone),
        };
        match &self.public_access_block {
            Err(error) if admits_everyone && error.status() != Status::Unsupported => None,
            block => Some(admits_everyone && !block.as_ref().is_ok_and(|block| PublicAccessBlock::among(block.as_ref()).contains(&PublicAccessBlock::RestrictPublicBuckets))),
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
