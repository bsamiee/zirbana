use std::collections::BTreeSet;

use aws_sdk_s3::types::PublicAccessBlockConfiguration;
use serde::Serialize;
use serde_json::json;
use zirbana_accounts::aws_sdk::policies::{Policy, Statement};
use zirbana_accounts::{Provider, ProviderError, Refusal, http::parse};

use super::Document;
use super::rules::{ManagedRule, replace_managed};
use crate::s3::ObjectStorage;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const CONTESTED: Refusal = Refusal::State("another statement of its policy already decides anonymous access");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) enum PublicAccess {
    Policy(Option<Policy>),
    Switch(bool),
    Served(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum PublicAccessBlock {
    BlockPublicAcls,
    BlockPublicPolicy,
    IgnorePublicAcls,
    RestrictPublicBuckets,
}

impl PublicAccessBlock {
    pub(super) fn among(configuration: Option<&PublicAccessBlockConfiguration>) -> BTreeSet<Self> {
        let flags = configuration.into_iter().flat_map(|flags| {
            [
                (Self::BlockPublicAcls, flags.block_public_acls),
                (Self::BlockPublicPolicy, flags.block_public_policy),
                (Self::IgnorePublicAcls, flags.ignore_public_acls),
                (Self::RestrictPublicBuckets, flags.restrict_public_buckets),
            ]
        });
        flags.filter(|(_, is_set)| *is_set == Some(true)).map(|(block, _)| block).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [POLICIES]

pub(super) fn merge_public_read(current: Option<&Policy>, bucket: &str, public: bool) -> Result<Option<Policy>, Refusal> {
    let listed = current.map_or_default(|policy| policy.statement.as_slice());
    let is_owned = |statement: &Statement| ManagedRule::PublicRead.names(statement.sid.as_deref());
    let is_contested = public && listed.iter().any(|statement| !is_owned(statement) && statement.names_everyone());
    (!is_contested).ok_or(CONTESTED)?;
    let desired = public.then(|| Statement {
        sid: Some(ManagedRule::PublicRead.id().to_owned()),
        principal: Some("*".into()),
        action: vec!["s3:GetObject".to_owned()],
        resource: vec![format!("arn:aws:s3:::{bucket}/*")],
        ..Statement::default()
    });
    let merged = replace_managed(listed, is_owned, desired, PartialEq::eq);
    Ok(merged.map(|statement| Policy { statement, ..current.cloned().unwrap_or_else(|| Vec::new().into()) }))
}

impl Document<ObjectStorage> for Option<Policy> {
    async fn read(store: &ObjectStorage, bucket: &str) -> Result<Self, ProviderError> {
        if store.provider == Provider::Cloudflare {
            return Err(store.provider.refuse(bucket, Refusal::State("R2 states who reads a bucket in its own API, which `buckets::cloudflare::Buckets` calls")));
        }
        let answer = store.read(store.s3.get_bucket_policy().bucket(bucket).send()).await?;
        answer.and_then(|answer| answer.policy).map(|text| parse(text.as_bytes())).transpose().map_err(ProviderError::sdk(store.provider, "decode the bucket policy"))
    }

    async fn write(self, store: &ObjectStorage, bucket: &str) -> Result<(), ProviderError> {
        match self.filter(|policy| !policy.statement.is_empty()) {
            Some(policy) => store.write(store.s3.put_bucket_policy().bucket(bucket).policy(json!(policy).to_string()).send()).await,
            None => store.write(store.s3.delete_bucket_policy().bucket(bucket).send()).await,
        }
    }
}

// --- [ACCESS_BLOCK]

pub(super) fn merge_block(current: Option<&PublicAccessBlockConfiguration>, public: bool) -> Option<PublicAccessBlockConfiguration> {
    let kept = current.and_then(PublicAccessBlockConfiguration::block_public_acls).unwrap_or_default();
    let desired = PublicAccessBlockConfiguration::builder().block_public_acls(kept).ignore_public_acls(true).block_public_policy(!public).restrict_public_buckets(!public).build();
    (PublicAccessBlock::among(Some(&desired)) != PublicAccessBlock::among(current)).then_some(desired)
}

impl Document<ObjectStorage> for Option<PublicAccessBlockConfiguration> {
    async fn read(store: &ObjectStorage, bucket: &str) -> Result<Self, ProviderError> {
        Ok(store.read(store.s3.get_public_access_block().bucket(bucket).send()).await?.and_then(|answer| answer.public_access_block_configuration))
    }

    async fn write(self, store: &ObjectStorage, bucket: &str) -> Result<(), ProviderError> {
        store.write(store.s3.put_public_access_block().bucket(bucket).set_public_access_block_configuration(self).send()).await
    }
}
