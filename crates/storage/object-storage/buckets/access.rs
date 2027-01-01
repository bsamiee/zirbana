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
    Policy(Policy),
    Switch(bool),
    Served,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum PublicAccessBlock {
    BlockPublicAcls,
    BlockPublicPolicy,
    IgnorePublicAcls,
    RestrictPublicBuckets,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [POLICIES]

pub(super) fn merge_public_read(current: &Policy, bucket: &str, public: bool) -> Result<Option<Policy>, Refusal> {
    let is_owned = |statement: &Statement| ManagedRule::PublicRead.names(statement.sid.as_deref());
    let is_contested = public && current.statement.iter().any(|statement| !is_owned(statement) && statement.names_everyone());
    (!is_contested).ok_or(CONTESTED)?;
    let desired = public.then(|| Statement {
        sid: Some(ManagedRule::PublicRead.id().to_owned()),
        principal: Some("*".into()),
        action: vec!["s3:GetObject".to_owned()],
        resource: vec![format!("arn:aws:s3:::{bucket}/*")],
        ..Statement::default()
    });
    Ok(replace_managed(&current.statement, is_owned, desired, PartialEq::eq).map(|statement| Policy { statement, ..current.clone() }))
}

impl Document<ObjectStorage> for Policy {
    async fn read(store: &ObjectStorage, bucket: &str) -> Result<Self, ProviderError> {
        if store.provider == Provider::Cloudflare {
            return Err(store.provider.refuse(bucket, Refusal::State("R2 states who reads a bucket in its own API, which `buckets::cloudflare::Buckets` calls")));
        }
        let answer = store.read(store.s3.get_bucket_policy().bucket(bucket).send()).await?;
        let policy = answer.and_then(|answer| answer.policy).map_or_else(|| Ok(Vec::new().into()), |text| parse(text.as_bytes()));
        policy.map_err(ProviderError::sdk(store.provider, "decode the bucket policy"))
    }

    async fn write(self, store: &ObjectStorage, bucket: &str) -> Result<(), ProviderError> {
        if self.statement.is_empty() {
            return store.write(store.s3.delete_bucket_policy().bucket(bucket).send()).await;
        }
        store.write(store.s3.put_bucket_policy().bucket(bucket).policy(json!(self).to_string()).send()).await
    }
}

// --- [ACCESS_BLOCK]

pub(super) fn merge_block(current: &BTreeSet<PublicAccessBlock>, public: bool) -> Option<BTreeSet<PublicAccessBlock>> {
    let own = current.get(&PublicAccessBlock::BlockPublicAcls).copied();
    let closed = [PublicAccessBlock::BlockPublicPolicy, PublicAccessBlock::RestrictPublicBuckets].into_iter().filter(|_| !public);
    let desired = own.into_iter().chain([PublicAccessBlock::IgnorePublicAcls]).chain(closed).collect::<BTreeSet<_>>();
    (desired != *current).then_some(desired)
}

impl Document<ObjectStorage> for BTreeSet<PublicAccessBlock> {
    async fn read(store: &ObjectStorage, bucket: &str) -> Result<Self, ProviderError> {
        let configuration = store.read(store.s3.get_public_access_block().bucket(bucket).send()).await?.and_then(|answer| answer.public_access_block_configuration);
        let flags = configuration.into_iter().flat_map(|flags| {
            [
                (PublicAccessBlock::BlockPublicAcls, flags.block_public_acls),
                (PublicAccessBlock::BlockPublicPolicy, flags.block_public_policy),
                (PublicAccessBlock::IgnorePublicAcls, flags.ignore_public_acls),
                (PublicAccessBlock::RestrictPublicBuckets, flags.restrict_public_buckets),
            ]
        });
        Ok(flags.filter(|(_, is_set)| *is_set == Some(true)).map(|(block, _)| block).collect())
    }

    async fn write(self, store: &ObjectStorage, bucket: &str) -> Result<(), ProviderError> {
        let has = |block| self.contains(&block);
        let builder = PublicAccessBlockConfiguration::builder().block_public_acls(has(PublicAccessBlock::BlockPublicAcls)).ignore_public_acls(has(PublicAccessBlock::IgnorePublicAcls));
        let configuration = builder.block_public_policy(has(PublicAccessBlock::BlockPublicPolicy)).restrict_public_buckets(has(PublicAccessBlock::RestrictPublicBuckets)).build();
        store.write(store.s3.put_public_access_block().bucket(bucket).public_access_block_configuration(configuration).send()).await
    }
}
