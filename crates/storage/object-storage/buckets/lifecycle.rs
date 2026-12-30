use core::num::NonZero;
use std::collections::BTreeSet;

use aws_sdk_s3::error::BuildError;
use aws_sdk_s3::types::{
    AbortIncompleteMultipartUpload, BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, NoncurrentVersionExpiration,
    TransitionDefaultMinimumObjectSize,
};
use itertools::Itertools;
use zirbana_accounts::{ProviderError, Refusal};

use super::{ManagedRule, Setting, UNREPRESENTABLE, replace_managed, revise};
use crate::s3::ObjectStorage;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Expiration {
    pub(super) days: Option<NonZero<u16>>,
    pub(super) replaced_days: Option<NonZero<u16>>,
}

impl Expiration {
    pub(super) const ABANDONED_UPLOAD_DAYS: NonZero<u16> = NonZero::new(7).unwrap();

    pub(super) const RELEASED_DAYS: NonZero<u16> = NonZero::new(1).unwrap();

    pub(super) const fn is_needed(self) -> bool { self.days.is_some() || self.replaced_days.is_some() }

    pub(super) fn merge(self, current: &[LifecycleRule]) -> Result<Option<Vec<LifecycleRule>>, Refusal> {
        let days = [self.days, self.replaced_days, Some(Self::ABANDONED_UPLOAD_DAYS)].map(|days| days.map(NonZero::from));
        let desired = self.is_needed().then(|| rule(Some(ManagedRule::Expiration.id()), "", days)).transpose().map_err(|_| UNREPRESENTABLE)?;
        Ok(replace_managed(current, |rule| ManagedRule::Expiration.names(rule.id()), desired, is_same))
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct Lifecycle {
    pub(super) rules: Vec<LifecycleRule>,
    smallest_transition: Option<TransitionDefaultMinimumObjectSize>,
}

impl Setting<ObjectStorage> for Lifecycle {
    async fn read(store: &ObjectStorage, bucket: &str) -> Result<Self, ProviderError> {
        let answer = store.read("read the bucket's lifecycle rules", store.s3.get_bucket_lifecycle_configuration().bucket(bucket).send()).await?;
        let (rules, smallest_transition) = answer.map_or_default(|answer| (answer.rules.unwrap_or_default(), answer.transition_default_minimum_object_size));
        Ok(Self { rules, smallest_transition })
    }

    async fn write(self, store: &ObjectStorage, bucket: &str) -> Result<(), ProviderError> {
        const WRITE: &str = "write the bucket's lifecycle rules";
        match BucketLifecycleConfiguration::builder().set_rules(Some(self.rules)).build() {
            Ok(configuration) if configuration.rules.is_empty() => store.write("delete the bucket's lifecycle rules", store.s3.delete_bucket_lifecycle().bucket(bucket).send()).await,
            Ok(configuration) => {
                let request = store.s3.put_bucket_lifecycle_configuration().bucket(bucket).lifecycle_configuration(configuration);
                store.write(WRITE, request.set_transition_default_minimum_object_size(self.smallest_transition).send()).await
            }
            Err(error) => Err(ProviderError::sdk(store.provider, WRITE)(error)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RULES]

pub(super) fn rule(id: Option<&str>, prefix: &str, [days, replaced, abandoned]: [Option<NonZero<i32>>; 3]) -> Result<LifecycleRule, BuildError> {
    let rule = LifecycleRule::builder().set_id(id.map(str::to_owned)).status(ExpirationStatus::Enabled).filter(LifecycleRuleFilter::builder().prefix(prefix).build());
    rule.set_expiration(days.map(|days| LifecycleExpiration::builder().days(days.get()).build()))
        .set_noncurrent_version_expiration(replaced.map(|replaced| NoncurrentVersionExpiration::builder().noncurrent_days(replaced.get()).build()))
        .set_abort_incomplete_multipart_upload(abandoned.map(|abandoned| AbortIncompleteMultipartUpload::builder().days_after_initiation(abandoned.get()).build()))
        .build()
}

fn is_same(actual: &LifecycleRule, expected: &LifecycleRule) -> bool {
    let mut comparable = expected.clone();
    comparable.filter = actual.filter.clone().filter(covers_bucket).or(comparable.filter);
    comparable.abort_incomplete_multipart_upload = actual.abort_incomplete_multipart_upload.clone().and(comparable.abort_incomplete_multipart_upload);
    *actual == comparable
}

fn covers_bucket(filter: &LifecycleRuleFilter) -> bool {
    filter.prefix().is_none_or(str::is_empty) && filter.tag().is_none() && filter.and().is_none() && filter.object_size_less_than().is_none() && filter.object_size_greater_than().is_none()
}

pub(super) fn is_released(rules: &[LifecycleRule]) -> bool {
    let released = Some(NonZero::<i32>::from(Expiration::RELEASED_DAYS).get());
    let replaced_days = |rule: &LifecycleRule| rule.noncurrent_version_expiration()?.noncurrent_days();
    rules.iter().any(|rule| ManagedRule::Expiration.names(rule.id()) && replaced_days(rule) == released && rule.expiration().and_then(LifecycleExpiration::days) != released)
}

pub(super) fn expiration_days(rules: &[LifecycleRule]) -> (BTreeSet<u32>, BTreeSet<&'static str>) {
    let enabled = rules.iter().filter(|rule| rule.status() == &ExpirationStatus::Enabled);
    let expirations = enabled.filter_map(|rule| Some((rule, rule.expiration().filter(|expiry| expiry.days().is_some() || expiry.date().is_some())?)));
    expirations
        .map(|(rule, expiry)| {
            #[expect(deprecated, reason = "S3 still returns Prefix for lifecycle rules created before Filter was introduced")]
            let prefix = rule.prefix();
            match (rule.filter(), prefix) {
                (Some(filter), _) if !covers_bucket(filter) => Err("a rule expires part of the bucket"),
                (None, Some(prefix)) if !prefix.is_empty() => Err("a rule expires part of the bucket"),
                (None, None) => Err("an expiration rule does not report its scope"),
                _ => expiry.days().and_then(|days| u32::try_from(days).ok()).filter(|days| *days > 0).ok_or("a rule expires the bucket on a date"),
            }
        })
        .partition_result()
}

// --- [REQUESTS]

impl ObjectStorage {
    pub(super) async fn expire(&self, bucket: &str, expiration: Expiration) -> Result<(), ProviderError> {
        let merged = |lifecycle: &Lifecycle| Ok(expiration.merge(&lifecycle.rules)?.map(|rules| Lifecycle { rules, smallest_transition: lifecycle.smallest_transition.clone() }));
        revise(self, bucket, merged).await.map(drop)
    }
}
