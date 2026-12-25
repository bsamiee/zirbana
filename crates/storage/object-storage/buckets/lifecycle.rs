use core::num::NonZero;
use std::collections::BTreeSet;

use aws_sdk_s3::operation::get_bucket_lifecycle_configuration::GetBucketLifecycleConfigurationOutput;
use aws_sdk_s3::types::{AbortIncompleteMultipartUpload, BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, NoncurrentVersionExpiration};
use itertools::Itertools;
use zirbana_accounts::{Provider, ProviderError, present};

use crate::client::{ObjectStorage, settled};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RULE: &str = "expiration";

pub(super) const ABANDONED_UPLOAD_DAYS: i32 = 7;

pub(super) const RELEASED_DAYS: NonZero<u32> = NonZero::<u32>::MIN;

const WRITE: &str = "write the bucket's lifecycle rules";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MERGING]

pub fn expiring(
    held: Option<&GetBucketLifecycleConfigurationOutput>,
    days: Option<NonZero<u32>>,
    replaced_days: Option<NonZero<u32>>,
    provider: Provider,
) -> Result<Option<GetBucketLifecycleConfigurationOutput>, ProviderError> {
    let count = |stated: Option<NonZero<u32>>| stated.map(|period| i32::try_from(period.get())).transpose().map_err(ProviderError::sdk(provider, WRITE));
    let expiration = count(days)?.map(|period| LifecycleExpiration::builder().days(period).build());
    let replaced = count(replaced_days)?.map(|period| NoncurrentVersionExpiration::builder().noncurrent_days(period).build());
    let wanted = (expiration.is_some() || replaced.is_some()).then(|| {
        let abandoned = AbortIncompleteMultipartUpload::builder().days_after_initiation(ABANDONED_UPLOAD_DAYS).build();
        let rule = LifecycleRule::builder().id(RULE).status(ExpirationStatus::Enabled).filter(LifecycleRuleFilter::builder().prefix("").build());
        rule.set_expiration(expiration).set_noncurrent_version_expiration(replaced).abort_incomplete_multipart_upload(abandoned).build()
    });
    let wanted = wanted.transpose().map_err(ProviderError::sdk(provider, WRITE))?;
    let (owned, others): (Vec<_>, Vec<_>) = held.map_or(&[][..], GetBucketLifecycleConfigurationOutput::rules).iter().partition(|rule| rule.id() == Some(RULE));
    let is_held = match (owned.as_slice(), &wanted) {
        ([], None) => true,
        ([actual], Some(expected)) => is_same(actual, expected),
        _ => false,
    };
    let merged = (!is_held).then(|| {
        let stated = GetBucketLifecycleConfigurationOutput::builder().set_rules(Some(others.into_iter().cloned().chain(wanted).collect()));
        stated.set_transition_default_minimum_object_size(held.and_then(|held| held.transition_default_minimum_object_size.clone())).build()
    });
    Ok(merged)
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

pub(super) fn is_released(lifecycle: &GetBucketLifecycleConfigurationOutput) -> bool {
    let released = Some(RELEASED_DAYS.get().cast_signed());
    let replaced_days = |rule: &LifecycleRule| rule.noncurrent_version_expiration()?.noncurrent_days();
    lifecycle.rules().iter().any(|rule| rule.id() == Some(RULE) && replaced_days(rule) == released && rule.expiration().and_then(LifecycleExpiration::days) != released)
}

pub(super) fn expiration_days(lifecycle: &GetBucketLifecycleConfigurationOutput) -> (BTreeSet<u32>, BTreeSet<&'static str>) {
    let enabled = lifecycle.rules().iter().filter(|rule| rule.status() == &ExpirationStatus::Enabled);
    let expiring = enabled.filter_map(|rule| Some((rule, rule.expiration().filter(|expiry| expiry.days().is_some() || expiry.date().is_some())?)));
    expiring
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
    pub(super) async fn lifecycle(&self, bucket: &str) -> Result<Option<GetBucketLifecycleConfigurationOutput>, ProviderError> {
        let held = present(self.s3.get_bucket_lifecycle_configuration().bucket(bucket).send().await.map_err(self.read_error("read the bucket's lifecycle rules")))?;
        let stated = held.filter(|held| !held.rules().is_empty()).map(|held| {
            let rules = GetBucketLifecycleConfigurationOutput::builder().set_rules(held.rules);
            rules.set_transition_default_minimum_object_size(held.transition_default_minimum_object_size).build()
        });
        Ok(stated)
    }

    pub(super) async fn expire(&self, bucket: &str, days: Option<NonZero<u32>>, replaced_days: Option<NonZero<u32>>) -> Result<(), ProviderError> {
        settled(
            async || self.lifecycle(bucket).await,
            |held: &Option<GetBucketLifecycleConfigurationOutput>| Ok(expiring(held.as_ref(), days, replaced_days, self.provider)?.map(Some)),
            async |stated: Option<GetBucketLifecycleConfigurationOutput>| match stated.filter(|stated| !stated.rules().is_empty()) {
                Some(GetBucketLifecycleConfigurationOutput { rules, transition_default_minimum_object_size: minimum, .. }) => {
                    let rules = BucketLifecycleConfiguration::builder().set_rules(rules).build().map_err(ProviderError::sdk(self.provider, WRITE))?;
                    let request = self.s3.put_bucket_lifecycle_configuration().bucket(bucket).lifecycle_configuration(rules).set_transition_default_minimum_object_size(minimum);
                    request.send().await.map(drop).map_err(self.write_error(WRITE))
                }
                None => self.s3.delete_bucket_lifecycle().bucket(bucket).send().await.map(drop).map_err(self.write_error("delete the bucket's lifecycle rules")),
            },
        )
        .await
        .map(drop)
    }
}
