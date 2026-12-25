use core::num::NonZero;
use std::collections::BTreeSet;

use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::types::{AbortIncompleteMultipartUpload, BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, NoncurrentVersionExpiration};
use itertools::Itertools;
use zirbana_accounts::{Provider, ProviderError};

use super::BucketChange;
use crate::client::ObjectStorage;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RULE: &str = "expiration";

const ABANDONED_UPLOAD_DAYS: i32 = 7;

const WRITE: &str = "write the bucket's lifecycle rules";

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub(super) async fn lifecycle(&self, bucket: &str) -> Result<Option<GetBucketLifecycleConfigurationOutput>, ProviderError> {
        self.setting(self.s3.get_bucket_lifecycle_configuration().bucket(bucket).send().await, "NoSuchLifecycleConfiguration", "read the bucket's lifecycle rules")
    }

    pub(super) async fn put_lifecycle(&self, bucket: &str, stated: Option<&GetBucketLifecycleConfigurationOutput>) -> Result<(), ProviderError> {
        let Some(stated) = stated else {
            return self.s3.delete_bucket_lifecycle().bucket(bucket).send().await.map(drop).map_err(self.write_error("delete the bucket's lifecycle rules"));
        };
        let rules = BucketLifecycleConfiguration::builder().set_rules(stated.rules.clone()).build().map_err(ProviderError::sdk(self.provider, WRITE))?;
        let request = self.s3.put_bucket_lifecycle_configuration().bucket(bucket).lifecycle_configuration(rules);
        request.set_transition_default_minimum_object_size(stated.transition_default_minimum_object_size.clone()).send().await.map(drop).map_err(self.write_error(WRITE))
    }
}

pub(super) fn expiration_change(
    current: Option<&GetBucketLifecycleConfigurationOutput>,
    current_days: Option<NonZero<u32>>,
    noncurrent_days: Option<NonZero<u32>>,
    provider: Provider,
) -> Result<Option<BucketChange>, ProviderError> {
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
    let minimum = current.and_then(|held| held.transition_default_minimum_object_size.clone());
    let stated = (!rules.is_empty()).then(|| GetBucketLifecycleConfigurationOutput::builder().set_rules(Some(rules)).set_transition_default_minimum_object_size(minimum).build());
    Ok(Some(BucketChange::PutLifecycle(stated)))
}

pub(super) fn replaced_days(lifecycle: &GetBucketLifecycleConfigurationOutput) -> Option<NonZero<u32>> {
    let owned = lifecycle.rules().iter().find(|rule| rule.id() == Some(RULE))?;
    owned.noncurrent_version_expiration()?.noncurrent_days().and_then(|days| u32::try_from(days).ok()).and_then(NonZero::new)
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
