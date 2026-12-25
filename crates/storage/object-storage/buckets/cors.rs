use std::collections::BTreeSet;

use aws_sdk_s3::types::{CorsConfiguration, CorsRule};
use zirbana_accounts::{Provider, ProviderError, present};

use crate::client::{ObjectStorage, settled};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RULE: &str = "browser-access";

const WRITE: &str = "write the bucket's cross-origin rules";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MERGING]

pub fn allowing(held: &[CorsRule], origins: &BTreeSet<String>, provider: Provider) -> Result<Option<Vec<CorsRule>>, ProviderError> {
    let ordered = |rule: &CorsRule| {
        let mut rule = rule.clone();
        rule.allowed_methods.sort();
        rule.allowed_origins.sort();
        rule
    };
    let wanted = stated(origins, provider)?;
    let (owned, others): (Vec<_>, Vec<_>) = held.iter().partition(|rule| rule.id() == Some(RULE));
    Ok((!owned.into_iter().map(ordered).eq(wanted.clone())).then(|| others.into_iter().cloned().chain(wanted).collect()))
}

pub(super) fn stated(origins: &BTreeSet<String>, provider: Provider) -> Result<Option<CorsRule>, ProviderError> {
    let rule = (!origins.is_empty()).then(|| {
        let rule = CorsRule::builder().id(RULE).allowed_headers("*").expose_headers("ETag").max_age_seconds(3_600);
        rule.set_allowed_methods(Some(["DELETE", "GET", "HEAD", "POST", "PUT"].map(str::to_owned).into())).set_allowed_origins(Some(origins.iter().cloned().collect())).build()
    });
    rule.transpose().map_err(ProviderError::sdk(provider, WRITE))
}

// --- [REQUESTS]

impl ObjectStorage {
    pub(super) async fn cors(&self, bucket: &str) -> Result<Vec<CorsRule>, ProviderError> {
        let answer = self.s3.get_bucket_cors().bucket(bucket).send().await.map_err(self.read_error("read the bucket's cross-origin rules"));
        Ok(present(answer)?.and_then(|answer| answer.cors_rules).unwrap_or_default())
    }

    pub(super) async fn allow_origins(&self, bucket: &str, origins: &BTreeSet<String>) -> Result<(), ProviderError> {
        let write = async |rules: Vec<CorsRule>| {
            if rules.is_empty() {
                self.s3.delete_bucket_cors().bucket(bucket).send().await.map(drop).map_err(self.write_error("delete the bucket's cross-origin rules"))
            } else {
                let rules = CorsConfiguration::builder().set_cors_rules(Some(rules)).build().map_err(ProviderError::sdk(self.provider, WRITE))?;
                self.s3.put_bucket_cors().bucket(bucket).cors_configuration(rules).send().await.map(drop).map_err(self.write_error(WRITE))
            }
        };
        settled(async || self.cors(bucket).await, |held: &Vec<CorsRule>| allowing(held, origins, self.provider), write).await.map(drop)
    }
}
