use core::num::NonZero;
use std::collections::BTreeSet;

use aws_sdk_s3::error::BuildError;
use aws_sdk_s3::types::{
    AbortIncompleteMultipartUpload, BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, NoncurrentVersionExpiration,
    TransitionDefaultMinimumObjectSize,
};
use itertools::Itertools;
use zirbana_accounts::{ProviderError, Refusal};

use super::{UNREPRESENTABLE, replace_managed};
use crate::s3::ObjectStorage;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RULE: &str = "expiration";

pub(super) const ABANDONED_UPLOAD_DAYS: i32 = 7;

pub(super) const RELEASED_DAYS: NonZero<i32> = NonZero::new(1).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MERGING]

pub fn merge_expiration_rule(held: &[LifecycleRule], days: Option<NonZero<i32>>, replaced_days: Option<NonZero<i32>>) -> Result<Option<Vec<LifecycleRule>>, Refusal> {
    let stated = days.or(replaced_days).map(|_| rule(Some(RULE), "", [days.map(NonZero::get), replaced_days.map(NonZero::get), Some(ABANDONED_UPLOAD_DAYS)]));
    Ok(replace_managed(held, |rule| rule.id() == Some(RULE), stated.transpose().map_err(|_| UNREPRESENTABLE)?, is_same))
}

pub(super) fn rule(id: Option<&str>, prefix: &str, [days, replaced, abandoned]: [Option<i32>; 3]) -> Result<LifecycleRule, BuildError> {
    let rule = LifecycleRule::builder().set_id(id.map(str::to_owned)).status(ExpirationStatus::Enabled).filter(LifecycleRuleFilter::builder().prefix(prefix).build());
    rule.set_expiration(days.map(|days| LifecycleExpiration::builder().days(days).build()))
        .set_noncurrent_version_expiration(replaced.map(|replaced| NoncurrentVersionExpiration::builder().noncurrent_days(replaced).build()))
        .set_abort_incomplete_multipart_upload(abandoned.map(|abandoned| AbortIncompleteMultipartUpload::builder().days_after_initiation(abandoned).build()))
        .build()
}

fn is_same(actual: &LifecycleRule, expected: &LifecycleRule) -> bool {
    let mut stated = expected.clone();
    stated.filter = actual.filter.clone().filter(covers_bucket).or(stated.filter);
    stated.abort_incomplete_multipart_upload = actual.abort_incomplete_multipart_upload.clone().and(stated.abort_incomplete_multipart_upload);
    *actual == stated
}

fn covers_bucket(filter: &LifecycleRuleFilter) -> bool {
    filter.prefix().is_none_or(str::is_empty) && filter.tag().is_none() && filter.and().is_none() && filter.object_size_less_than().is_none() && filter.object_size_greater_than().is_none()
}

// --- [READING]

pub(super) fn is_released(rules: &[LifecycleRule]) -> bool {
    let released = Some(RELEASED_DAYS.get());
    let replaced_days = |rule: &LifecycleRule| rule.noncurrent_version_expiration()?.noncurrent_days();
    rules.iter().any(|rule| rule.id() == Some(RULE) && replaced_days(rule) == released && rule.expiration().and_then(LifecycleExpiration::days) != released)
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
    pub(super) async fn lifecycle(&self, bucket: &str) -> Result<(Vec<LifecycleRule>, Option<TransitionDefaultMinimumObjectSize>), ProviderError> {
        let answer = self.read("read the bucket's lifecycle rules", self.s3.get_bucket_lifecycle_configuration().bucket(bucket).send()).await?;
        Ok(answer.map_or_default(|answer| (answer.rules.unwrap_or_default(), answer.transition_default_minimum_object_size)))
    }

    pub(super) async fn expire(&self, bucket: &str, days: Option<NonZero<i32>>, replaced_days: Option<NonZero<i32>>) -> Result<(), ProviderError> {
        const WRITE: &str = "write the bucket's lifecycle rules";
        let merged = |(rules, smallest): &(Vec<LifecycleRule>, Option<TransitionDefaultMinimumObjectSize>)| {
            Ok::<_, Refusal>(merge_expiration_rule(rules, days, replaced_days)?.map(|rules| (rules, smallest.clone())))
        };
        let write = async |(rules, smallest)| match BucketLifecycleConfiguration::builder().set_rules(Some(rules)).build() {
            Ok(stated) if stated.rules.is_empty() => self.write("delete the bucket's lifecycle rules", self.s3.delete_bucket_lifecycle().bucket(bucket).send()).await,
            Ok(stated) => {
                let request = self.s3.put_bucket_lifecycle_configuration().bucket(bucket).lifecycle_configuration(stated);
                self.write(WRITE, request.set_transition_default_minimum_object_size(smallest).send()).await
            }
            Err(error) => Err(ProviderError::sdk(self.provider, WRITE)(error)),
        };
        self.reconcile(bucket, || self.lifecycle(bucket), merged, write).await.map(drop)
    }
}
