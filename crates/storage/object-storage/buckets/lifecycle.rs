use core::num::NonZero;
use std::collections::BTreeSet;

use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::types::{BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, NoncurrentVersionExpiration, TransitionDefaultMinimumObjectSize};
use itertools::Itertools;

use crate::client::ObjectStorage;
use crate::errors::{StorageError, has_code, input_error, read_error, write_error};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum RuleChange {
    Put { rules: BucketLifecycleConfiguration, minimum: Option<TransitionDefaultMinimumObjectSize> },
    Delete,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn expiration_change(
    current: Option<&GetBucketLifecycleConfigurationOutput>,
    bucket: &str,
    rule_id: &str,
    current_days: Option<NonZero<u32>>,
    noncurrent_days: Option<NonZero<u32>>,
) -> Result<Option<RuleChange>, StorageError> {
    const OPERATION: &str = "PutBucketLifecycleConfiguration";
    let count = |days: NonZero<u32>| i32::try_from(days.get()).map_err(input_error(OPERATION, bucket));
    let expiration = current_days.map(count).transpose()?.map(|days| LifecycleExpiration::builder().days(days).build());
    let replaced = noncurrent_days.map(count).transpose()?.map(|days| NoncurrentVersionExpiration::builder().noncurrent_days(days).build());
    let wanted = (expiration.is_some() || replaced.is_some())
        .then(|| {
            let rule = LifecycleRule::builder().id(rule_id).status(ExpirationStatus::Enabled).filter(LifecycleRuleFilter::builder().prefix("").build());
            rule.set_expiration(expiration).set_noncurrent_version_expiration(replaced).build().map_err(input_error(OPERATION, bucket))
        })
        .transpose()?;
    let is_owned = |rule: &&LifecycleRule| rule.id() == Some(rule_id);
    let observed = current.map_or(&[][..], GetBucketLifecycleConfigurationOutput::rules);
    let mut held = observed.iter().filter(is_owned);
    let unchanged = match (held.next(), held.next(), &wanted) {
        (None, _, None) => true,
        (Some(actual), None, Some(expected)) => is_same(actual, expected),
        _ => false,
    };
    if unchanged {
        return Ok(None);
    }
    let rules = observed.iter().filter(|rule| !is_owned(rule)).cloned().chain(wanted).collect::<Vec<_>>();
    if rules.is_empty() {
        return Ok(Some(RuleChange::Delete));
    }
    let rules = BucketLifecycleConfiguration::builder().set_rules(Some(rules)).build().map_err(input_error(OPERATION, bucket))?;
    Ok(Some(RuleChange::Put { rules, minimum: current.and_then(|configuration| configuration.transition_default_minimum_object_size.clone()) }))
}

fn is_same(actual: &LifecycleRule, expected: &LifecycleRule) -> bool {
    let matches_every_object = || {
        let mut normalized = actual.clone();
        normalized.filter.clone_from(&expected.filter);
        actual.filter == Some(LifecycleRuleFilter::builder().build()) && normalized == *expected
    };
    actual == expected || matches_every_object()
}

impl ObjectStorage {
    pub async fn lifecycle(&self, bucket: &str) -> Result<Option<GetBucketLifecycleConfigurationOutput>, StorageError> {
        match self.s3.get_bucket_lifecycle_configuration().bucket(bucket).send().await {
            Ok(output) => Ok(Some(output)),
            Err(error) if has_code(&error, "NoSuchLifecycleConfiguration") => Ok(None),
            Err(error) => Err(read_error("GetBucketLifecycleConfiguration", bucket)(error)),
        }
    }

    pub(crate) async fn change_lifecycle(&self, bucket: &str, change: &RuleChange) -> Result<(), StorageError> {
        match change {
            RuleChange::Delete => self.s3.delete_bucket_lifecycle().bucket(bucket).send().await.map(drop).map_err(write_error("DeleteBucketLifecycle", bucket)),
            RuleChange::Put { rules, minimum } => self
                .s3
                .put_bucket_lifecycle_configuration()
                .bucket(bucket)
                .lifecycle_configuration(rules.clone())
                .set_transition_default_minimum_object_size(minimum.clone())
                .send()
                .await
                .map(drop)
                .map_err(write_error("PutBucketLifecycleConfiguration", bucket)),
        }
    }
}

pub(super) fn expiration_days(lifecycle: &GetBucketLifecycleConfigurationOutput) -> (BTreeSet<u32>, BTreeSet<&'static str>) {
    let applies_to_bucket = |filter: &LifecycleRuleFilter| {
        filter.prefix().is_none_or(str::is_empty) && filter.tag().is_none() && filter.and().is_none() && filter.object_size_less_than().is_none() && filter.object_size_greater_than().is_none()
    };
    lifecycle
        .rules()
        .iter()
        .filter_map(|rule| {
            let expiry = rule.expiration()?;
            (rule.status() == &ExpirationStatus::Enabled && (expiry.days().is_some() || expiry.date().is_some())).then_some((rule, expiry))
        })
        .map(|(rule, expiry)| {
            #[expect(deprecated, reason = "S3 still returns Prefix for lifecycle rules created before Filter was introduced")]
            let prefix = rule.prefix();
            match (rule.filter(), prefix) {
                (Some(filter), _) if !applies_to_bucket(filter) => Err("A scoped expiration rule also applies to this bucket"),
                (None, Some(prefix)) if !prefix.is_empty() => Err("A scoped expiration rule also applies to this bucket"),
                (None, None) => Err("An expiration rule does not report its object scope"),
                _ => expiry.days().and_then(|days| u32::try_from(days).ok()).filter(|days| *days > 0).ok_or("A bucket-wide expiration rule does not specify a positive day count"),
            }
        })
        .partition_result()
}
