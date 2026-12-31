use core::num::NonZero;
use std::collections::BTreeSet;

use aws_sdk_s3::error::BuildError;
use aws_sdk_s3::types::{
    AbortIncompleteMultipartUpload, BucketLifecycleConfiguration, CorsConfiguration, CorsRule, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter, NoncurrentVersionExpiration,
    TransitionDefaultMinimumObjectSize,
};
use itertools::Itertools;
use zirbana_accounts::{ProviderError, Refusal};

use super::{Document, UNREPRESENTABLE};
use crate::s3::ObjectStorage;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub(super) enum ManagedRule {
    #[strum(to_string = "PublicRead")]
    PublicRead,
    Expiration,
    BrowserAccess,
    Retention,
}

impl ManagedRule {
    pub(super) fn id(self) -> &'static str { self.into() }

    pub(super) fn names(self, id: Option<&str>) -> bool { id == Some(self.id()) }
}

// --- [LIFECYCLE]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Expiration {
    pub(super) days: Option<NonZero<u16>>,
    pub(super) replaced_days: Option<NonZero<u16>>,
    pub(super) unfinished_days: Option<NonZero<u16>>,
}

impl Expiration {
    pub(super) const RELEASED_DAYS: NonZero<u16> = NonZero::new(1).unwrap();

    pub(super) const fn is_for_objects(self) -> bool { self.days.is_some() || self.replaced_days.is_some() }

    pub(super) fn native(self) -> Option<[Option<NonZero<i32>>; 3]> {
        let days = [self.days, self.replaced_days, self.unfinished_days];
        days.iter().any(Option::is_some).then(|| days.map(|days| days.map(NonZero::from)))
    }

    pub(super) fn merge(self, current: &Lifecycle) -> Result<Option<Lifecycle>, Refusal> {
        let unfinished_days = self.unfinished_days.filter(|days| self.is_for_objects() || !current.ends_uploads_within(*days));
        let desired = Self { unfinished_days, ..self }.native().map(|days| lifecycle_rule(Some(ManagedRule::Expiration.id()), "", days)).transpose().map_err(|_| UNREPRESENTABLE)?;
        let merged = replace_managed(&current.rules, |rule| ManagedRule::Expiration.names(rule.id()), desired, is_same_expiration);
        Ok(merged.map(|rules| Lifecycle { rules, smallest_transition: current.smallest_transition.clone() }))
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct Lifecycle {
    pub(super) rules: Vec<LifecycleRule>,
    pub(super) smallest_transition: Option<TransitionDefaultMinimumObjectSize>,
}

impl Lifecycle {
    fn managed(&self) -> Option<&LifecycleRule> { self.rules.iter().find(|rule| ManagedRule::Expiration.names(rule.id())) }

    pub(super) fn is_for_objects(&self) -> bool { self.managed().is_some_and(|rule| rule.expiration().is_some() || rule.noncurrent_version_expiration().is_some()) }

    pub(super) fn unfinished_days(&self) -> Option<i32> { self.managed()?.abort_incomplete_multipart_upload()?.days_after_initiation() }

    fn ends_uploads_within(&self, days: NonZero<u16>) -> bool {
        let others = self.rules.iter().filter(|rule| rule.status() == &ExpirationStatus::Enabled && !ManagedRule::Expiration.names(rule.id()) && rule.filter().is_some_and(covers_bucket));
        let mut ends = others.filter_map(|rule| rule.abort_incomplete_multipart_upload()?.days_after_initiation());
        ends.any(|end| end <= i32::from(days.get()))
    }

    pub(super) fn is_released(&self) -> bool {
        let released = Some(NonZero::<i32>::from(Expiration::RELEASED_DAYS).get());
        let replaced_days = |rule: &LifecycleRule| rule.noncurrent_version_expiration()?.noncurrent_days();
        self.rules.iter().any(|rule| ManagedRule::Expiration.names(rule.id()) && replaced_days(rule) == released && rule.expiration().and_then(LifecycleExpiration::days) != released)
    }

    pub(super) fn expiration_days(&self) -> (BTreeSet<u32>, BTreeSet<&'static str>) {
        let enabled = self.rules.iter().filter(|rule| rule.status() == &ExpirationStatus::Enabled);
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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn replace_managed<T: Clone>(current: &[T], is_owned: impl Fn(&T) -> bool, desired: impl IntoIterator<Item = T>, is_same: impl Fn(&T, &T) -> bool) -> Option<Vec<T>> {
    let desired = desired.into_iter().collect::<Vec<_>>();
    let (owned, others): (Vec<_>, Vec<_>) = current.iter().partition(|rule| is_owned(rule));
    let is_current = owned.len() == desired.len() && desired.iter().all(|expected| owned.iter().any(|actual| is_same(actual, expected)));
    (!is_current).then(|| others.into_iter().cloned().chain(desired).collect())
}

// --- [LIFECYCLE]

pub(super) fn lifecycle_rule(id: Option<&str>, prefix: &str, [days, replaced, abandoned]: [Option<NonZero<i32>>; 3]) -> Result<LifecycleRule, BuildError> {
    let rule = LifecycleRule::builder().set_id(id.map(str::to_owned)).status(ExpirationStatus::Enabled).filter(LifecycleRuleFilter::builder().prefix(prefix).build());
    rule.set_expiration(days.map(|days| LifecycleExpiration::builder().days(days.get()).build()))
        .set_noncurrent_version_expiration(replaced.map(|replaced| NoncurrentVersionExpiration::builder().noncurrent_days(replaced.get()).build()))
        .set_abort_incomplete_multipart_upload(abandoned.map(|abandoned| AbortIncompleteMultipartUpload::builder().days_after_initiation(abandoned.get()).build()))
        .build()
}

fn is_same_expiration(actual: &LifecycleRule, expected: &LifecycleRule) -> bool {
    let mut comparable = expected.clone();
    comparable.filter = actual.filter.clone().filter(covers_bucket).or(comparable.filter);
    comparable.abort_incomplete_multipart_upload = actual.abort_incomplete_multipart_upload.clone().and(comparable.abort_incomplete_multipart_upload);
    *actual == comparable
}

fn covers_bucket(filter: &LifecycleRuleFilter) -> bool {
    filter.prefix().is_none_or(str::is_empty) && filter.tag().is_none() && filter.and().is_none() && filter.object_size_less_than().is_none() && filter.object_size_greater_than().is_none()
}

impl Document<ObjectStorage> for Lifecycle {
    async fn read(store: &ObjectStorage, bucket: &str) -> Result<Self, ProviderError> {
        let answer = store.read(store.s3.get_bucket_lifecycle_configuration().bucket(bucket).send()).await?;
        let (rules, smallest_transition) = answer.map_or_default(|answer| (answer.rules.unwrap_or_default(), answer.transition_default_minimum_object_size));
        Ok(Self { rules, smallest_transition })
    }

    async fn write(self, store: &ObjectStorage, bucket: &str) -> Result<(), ProviderError> {
        if self.rules.is_empty() {
            return store.write(store.s3.delete_bucket_lifecycle().bucket(bucket).send()).await;
        }
        let configuration = BucketLifecycleConfiguration::builder().set_rules(Some(self.rules)).build().map_err(|_| store.provider.refuse(bucket, UNREPRESENTABLE))?;
        let request = store.s3.put_bucket_lifecycle_configuration().bucket(bucket).lifecycle_configuration(configuration);
        store.write(request.set_transition_default_minimum_object_size(self.smallest_transition).send()).await
    }
}

// --- [WEB_ORIGINS]

pub(super) fn merge_browser_rule(current: &[CorsRule], origins: &BTreeSet<String>) -> Result<Option<Vec<CorsRule>>, Refusal> {
    let is_same = |actual: &CorsRule, expected: &CorsRule| {
        let mut ordered = actual.clone();
        ordered.allowed_methods.sort();
        ordered.allowed_origins.sort();
        ordered == *expected
    };
    Ok(replace_managed(current, |rule| ManagedRule::BrowserAccess.names(rule.id()), browser_rule(origins)?, is_same))
}

pub(super) fn browser_rule(origins: &BTreeSet<String>) -> Result<Option<CorsRule>, Refusal> {
    let rule = (!origins.is_empty()).then(|| {
        let rule = CorsRule::builder().id(ManagedRule::BrowserAccess.id()).allowed_headers("*").expose_headers("ETag").max_age_seconds(3_600);
        rule.set_allowed_methods(Some(["DELETE", "GET", "HEAD", "POST", "PUT"].map(str::to_owned).into())).set_allowed_origins(Some(origins.iter().cloned().collect())).build()
    });
    rule.transpose().map_err(|_| UNREPRESENTABLE)
}

impl Document<ObjectStorage> for Vec<CorsRule> {
    async fn read(store: &ObjectStorage, bucket: &str) -> Result<Self, ProviderError> {
        Ok(store.read(store.s3.get_bucket_cors().bucket(bucket).send()).await?.and_then(|answer| answer.cors_rules).unwrap_or_default())
    }

    async fn write(self, store: &ObjectStorage, bucket: &str) -> Result<(), ProviderError> {
        if self.is_empty() {
            return store.write(store.s3.delete_bucket_cors().bucket(bucket).send()).await;
        }
        let configuration = CorsConfiguration::builder().set_cors_rules(Some(self)).build().map_err(|_| store.provider.refuse(bucket, UNREPRESENTABLE))?;
        store.write(store.s3.put_bucket_cors().bucket(bucket).cors_configuration(configuration).send()).await
    }
}
