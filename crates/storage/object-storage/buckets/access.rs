use aws_sdk_s3::types::PublicAccessBlockConfiguration;
use futures::future::OptionFuture;
use http::StatusCode;
use serde_json::json;
use zirbana_accounts::aws_sdk::policies::{Policy, Statement};
use zirbana_accounts::{Provider, ProviderError, Refusal, http::parse};

use super::changes::{Change, Setting};
use super::rules::{ManagedRule, replace_managed};
use super::settings::BucketSettings;
use super::{Bucket, BucketSpec, Document, Need, revise};
use crate::s3::{ObjectStorage, is_unsupported};

// --- [VALUES] --------------------------------------------------------------------------

const CONTESTED: Refusal = Refusal::State("another statement of its policy already decides anonymous access");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Access {
    Policy(Option<Policy>),
    Switch(bool),
    Served(String),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CHANGES]

impl Bucket {
    pub(super) fn access_changes(&self, name: &str, spec: Option<&BucketSpec>, settings: &BucketSettings<'_>) -> Result<[Option<Change>; 2], Refusal> {
        let public = spec.is_some_and(|spec| spec.public);
        let is_private = spec.is_some() && !public;
        let access = self.access.read(if public { Need::Support } else { Need::Read })?;
        let block = match (spec, access) {
            (Some(_), Some(Access::Policy(_))) => self.public_access_block.read(Need::Read)?,
            (Some(_), Some(Access::Switch(_) | Access::Served(_)) | None) => None,
            (None, _) => self.public_access_block.known(),
        };
        let is_switched = match access {
            Some(Access::Served(_)) if is_private => return Err(Refusal::State("the custom domain serves it to everyone. Disable the domain first")),
            Some(Access::Served(_)) | None => false,
            Some(Access::Switch(is_public)) => *is_public != public,
            Some(Access::Policy(policy)) => {
                let merged = merge_public_read(policy.as_ref(), name, public)?;
                let is_contested = is_private && merged.as_ref().or(policy.as_ref()).is_some_and(Policy::admits_everyone);
                (!is_contested).ok_or(CONTESTED)?;
                merged.is_some() || public && block.is_some_and(|block| merge_public_access_block(block.as_ref(), false).is_some())
            }
        };
        let is_ignoring = spec.is_some() && block.is_some_and(|block| merge_public_acls(block.as_ref()).is_some());
        let ignored = block.map(|block| block.as_ref().is_some_and(|block| block.ignore_public_acls == Some(true)));
        Ok([is_switched.then(|| Change::new("public", public, settings.public, Setting::Public(public))), is_ignoring.then(|| Change::new("ignorePublicAcls", true, ignored, Setting::IgnoredAcls))])
    }
}

fn merge_public_read(current: Option<&Policy>, bucket: &str, public: bool) -> Result<Option<Policy>, Refusal> {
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

fn merge_public_access_block(current: Option<&PublicAccessBlockConfiguration>, are_blocked: bool) -> Option<PublicAccessBlockConfiguration> {
    let current = current.filter(|block| [block.block_public_policy, block.restrict_public_buckets].iter().any(|flag| flag.unwrap_or_default() != are_blocked))?;
    let desired = PublicAccessBlockConfiguration::builder().block_public_policy(are_blocked).restrict_public_buckets(are_blocked);
    Some(desired.set_block_public_acls(current.block_public_acls).set_ignore_public_acls(current.ignore_public_acls).build())
}

pub(super) fn merge_public_acls(current: Option<&PublicAccessBlockConfiguration>) -> Option<PublicAccessBlockConfiguration> {
    let mut block = current.cloned().unwrap_or_else(|| PublicAccessBlockConfiguration::builder().build());
    (block.ignore_public_acls.replace(true) != Some(true)).then_some(block)
}

// --- [REQUESTS]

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

impl Document<ObjectStorage> for Option<PublicAccessBlockConfiguration> {
    async fn read(store: &ObjectStorage, bucket: &str) -> Result<Self, ProviderError> {
        Ok(store.read(store.s3.get_public_access_block().bucket(bucket).send()).await?.and_then(|answer| answer.public_access_block_configuration))
    }

    async fn write(self, store: &ObjectStorage, bucket: &str) -> Result<(), ProviderError> {
        store.write(store.s3.put_public_access_block().bucket(bucket).set_public_access_block_configuration(self).send()).await
    }
}

impl ObjectStorage {
    pub(super) async fn set_public(&self, bucket: &str, public: bool) -> Result<bool, ProviderError> {
        let merged = |policy: &Option<Policy>| merge_public_read(policy.as_ref(), bucket, public).map(|merged| merged.map(Some));
        let remaining = if public { None } else { self.require(bucket, merged(&Option::<Policy>::read(self, bucket).await?))? };
        let is_switching = public || remaining.is_some_and(|remaining| !remaining.as_ref().is_some_and(Policy::admits_everyone));
        let blocked = |block: &Option<PublicAccessBlockConfiguration>| Ok(merge_public_access_block(block.as_ref(), !public).map(Some));
        let is_switched = match OptionFuture::from(is_switching.then(|| revise(self, bucket, blocked))).await {
            Some(Err(error)) if is_unsupported(&error) || !public && error.status() == Some(StatusCode::FORBIDDEN) => false,
            switched => switched.transpose()?.unwrap_or_default(),
        };
        revise(self, bucket, merged).await.map_err(|error| if is_switched { error.unconfirmed() } else { error })
    }
}
