use std::collections::BTreeSet;

use aws_sdk_s3::types::{CorsConfiguration, CorsRule};
use zirbana_accounts::{ProviderError, Refusal};

use super::{ManagedRule, Setting, UNREPRESENTABLE, replace_managed, revise};
use crate::s3::ObjectStorage;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RULES]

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

// --- [REQUESTS]

impl Setting<ObjectStorage> for Vec<CorsRule> {
    async fn read(store: &ObjectStorage, bucket: &str) -> Result<Self, ProviderError> {
        let answer = store.read("read the bucket's cross-origin rules", store.s3.get_bucket_cors().bucket(bucket).send()).await?;
        Ok(answer.and_then(|answer| answer.cors_rules).unwrap_or_default())
    }

    async fn write(self, store: &ObjectStorage, bucket: &str) -> Result<(), ProviderError> {
        const WRITE: &str = "write the bucket's cross-origin rules";
        match CorsConfiguration::builder().set_cors_rules(Some(self)).build() {
            Ok(rules) if rules.cors_rules.is_empty() => store.write("delete the bucket's cross-origin rules", store.s3.delete_bucket_cors().bucket(bucket).send()).await,
            Ok(rules) => store.write(WRITE, store.s3.put_bucket_cors().bucket(bucket).cors_configuration(rules).send()).await,
            Err(error) => Err(ProviderError::sdk(store.provider, WRITE)(error)),
        }
    }
}

impl ObjectStorage {
    pub(super) async fn allow_origins(&self, bucket: &str, origins: &BTreeSet<String>) -> Result<(), ProviderError> {
        revise(self, bucket, |rules: &Vec<CorsRule>| merge_browser_rule(rules, origins)).await.map(drop)
    }
}
