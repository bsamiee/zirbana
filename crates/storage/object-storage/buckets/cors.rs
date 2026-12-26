use std::collections::BTreeSet;

use aws_sdk_s3::types::{CorsConfiguration, CorsRule};
use zirbana_accounts::{ProviderError, Refusal};

use super::{UNREPRESENTABLE, replace_managed};
use crate::s3::ObjectStorage;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RULE: &str = "browser-access";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MERGING]

pub fn merge_browser_rule(held: &[CorsRule], origins: &BTreeSet<String>) -> Result<Option<Vec<CorsRule>>, Refusal> {
    let is_same = |actual: &CorsRule, expected: &CorsRule| {
        let mut ordered = actual.clone();
        ordered.allowed_methods.sort();
        ordered.allowed_origins.sort();
        ordered == *expected
    };
    Ok(replace_managed(held, |rule| rule.id() == Some(RULE), browser_rule(origins)?, is_same))
}

pub(super) fn browser_rule(origins: &BTreeSet<String>) -> Result<Option<CorsRule>, Refusal> {
    let rule = (!origins.is_empty()).then(|| {
        let rule = CorsRule::builder().id(RULE).allowed_headers("*").expose_headers("ETag").max_age_seconds(3_600);
        rule.set_allowed_methods(Some(["DELETE", "GET", "HEAD", "POST", "PUT"].map(str::to_owned).into())).set_allowed_origins(Some(origins.iter().cloned().collect())).build()
    });
    rule.transpose().map_err(|_| UNREPRESENTABLE)
}

// --- [REQUESTS]

impl ObjectStorage {
    pub(super) async fn cors(&self, bucket: &str) -> Result<Vec<CorsRule>, ProviderError> {
        let answer = self.read("read the bucket's cross-origin rules", self.s3.get_bucket_cors().bucket(bucket).send()).await?;
        Ok(answer.and_then(|answer| answer.cors_rules).unwrap_or_default())
    }

    pub(super) async fn allow_origins(&self, bucket: &str, origins: &BTreeSet<String>) -> Result<(), ProviderError> {
        const WRITE: &str = "write the bucket's cross-origin rules";
        let write = async |rules| match CorsConfiguration::builder().set_cors_rules(Some(rules)).build() {
            Ok(stated) if stated.cors_rules.is_empty() => self.write("delete the bucket's cross-origin rules", self.s3.delete_bucket_cors().bucket(bucket).send()).await,
            Ok(stated) => self.write(WRITE, self.s3.put_bucket_cors().bucket(bucket).cors_configuration(stated).send()).await,
            Err(error) => Err(ProviderError::sdk(self.provider, WRITE)(error)),
        };
        self.reconcile(bucket, || self.cors(bucket), |held: &Vec<CorsRule>| merge_browser_rule(held, origins), write).await.map(drop)
    }
}
