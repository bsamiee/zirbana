use core::num::NonZero;
use std::collections::BTreeSet;

use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::types::{
    AbortIncompleteMultipartUpload, BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, NoncurrentVersionExpiration,
    TransitionDefaultMinimumObjectSize,
};
use itertools::Itertools;
use zirbana_accounts::{Provider, ProviderError};

use crate::client::{ObjectStorage, has_code};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RULE: &str = "expiration";

const ABANDONED_UPLOAD_DAYS: i32 = 7;

const WRITE: &str = "write the bucket's lifecycle rules";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum RuleChange {
    Put { rules: BucketLifecycleConfiguration, minimum: Option<TransitionDefaultMinimumObjectSize> },
    Delete,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub(super) async fn lifecycle(&self, bucket: &str) -> Result<Option<GetBucketLifecycleConfigurationOutput>, ProviderError> {
        match self.s3.get_bucket_lifecycle_configuration().bucket(bucket).send().await {
            Err(error) if has_code(&error, "NoSuchLifecycleConfiguration") => Ok(None),
            answer => answer.map(Some).map_err(self.read_error("read the bucket's lifecycle rules")),
        }
    }

    pub(super) async fn change_lifecycle(&self, bucket: &str, change: &RuleChange) -> Result<(), ProviderError> {
        match change {
            RuleChange::Delete => self.s3.delete_bucket_lifecycle().bucket(bucket).send().await.map(drop).map_err(self.write_error("delete the bucket's lifecycle rules")),
            RuleChange::Put { rules, minimum } => {
                let request = self.s3.put_bucket_lifecycle_configuration().bucket(bucket).lifecycle_configuration(rules.clone());
                request.set_transition_default_minimum_object_size(minimum.clone()).send().await.map(drop).map_err(self.write_error(WRITE))
            }
        }
    }
}

pub(super) fn expiration_change(
    current: Option<&GetBucketLifecycleConfigurationOutput>,
    current_days: Option<NonZero<u32>>,
    noncurrent_days: Option<NonZero<u32>>,
    provider: Provider,
) -> Result<Option<RuleChange>, ProviderError> {
    let count = |days: NonZero<u32>| i32::try_from(days.get()).map_err(ProviderError::sdk(provider, WRITE));
    let expiration = current_days.map(count).transpose()?.map(|days| LifecycleExpiration::builder().days(days).build());
    let replaced = noncurrent_days.map(count).transpose()?.map(|days| NoncurrentVersionExpiration::builder().noncurrent_days(days).build());
    let wanted = (expiration.is_some() || replaced.is_some())
        .then(|| {
            let abandoned = AbortIncompleteMultipartUpload::builder().days_after_initiation(ABANDONED_UPLOAD_DAYS).build();
            let rule = LifecycleRule::builder().id(RULE).status(ExpirationStatus::Enabled).filter(LifecycleRuleFilter::builder().prefix("").build());
            rule.set_expiration(expiration).set_noncurrent_version_expiration(replaced).abort_incomplete_multipart_upload(abandoned).build().map_err(ProviderError::sdk(provider, WRITE))
        })
        .transpose()?;
    let is_owned = |rule: &&LifecycleRule| rule.id() == Some(RULE);
    let observed = current.map_or(&[][..], GetBucketLifecycleConfigurationOutput::rules);
    let unchanged = match (observed.iter().filter(is_owned).collect::<Vec<_>>().as_slice(), &wanted) {
        ([], None) => true,
        ([actual], Some(expected)) => is_same(actual, expected),
        _ => false,
    };
    if unchanged {
        return Ok(None);
    }
    let rules = observed.iter().filter(|rule| !is_owned(rule)).cloned().chain(wanted).collect::<Vec<_>>();
    if rules.is_empty() {
        return Ok(Some(RuleChange::Delete));
    }
    let rules = BucketLifecycleConfiguration::builder().set_rules(Some(rules)).build().map_err(ProviderError::sdk(provider, WRITE))?;
    Ok(Some(RuleChange::Put { rules, minimum: current.and_then(|configuration| configuration.transition_default_minimum_object_size.clone()) }))
}

fn is_same(actual: &LifecycleRule, expected: &LifecycleRule) -> bool {
    let is_unfiltered = actual.filter == Some(LifecycleRuleFilter::builder().build());
    let mut stated = expected.clone();
    stated.filter = if is_unfiltered { actual.filter.clone() } else { stated.filter };
    stated.abort_incomplete_multipart_upload = actual.abort_incomplete_multipart_upload.clone().and(stated.abort_incomplete_multipart_upload);
    *actual == stated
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
                (Some(filter), _) if !applies_to_bucket(filter) => Err("a rule expires part of the bucket"),
                (None, Some(prefix)) if !prefix.is_empty() => Err("a rule expires part of the bucket"),
                (None, None) => Err("an expiration rule does not report its scope"),
                _ => expiry.days().and_then(|days| u32::try_from(days).ok()).filter(|days| *days > 0).ok_or("a rule expires the bucket on a date"),
            }
        })
        .partition_result()
}
