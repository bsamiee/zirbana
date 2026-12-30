use core::{iter, slice};

use aws_sdk_s3::types::PublicAccessBlockConfiguration;
use futures::future::OptionFuture;
use http::StatusCode;
use serde_json::{Map, Value, json};
use zirbana_accounts::{Provider, ProviderError, Refusal, http::parse};

use super::{ManagedRule, Setting, replace_managed, revise};
use crate::s3::{ObjectStorage, is_unsupported};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Access {
    Policy(Option<Value>),
    Switch(bool),
    Served(String),
}

impl Access {
    pub(super) fn is_public(&self) -> bool {
        match self {
            Self::Switch(is_public) => *is_public,
            Self::Served(_) => true,
            Self::Policy(policy) => allows_anonymous(policy.as_ref()),
        }
    }

    pub(super) fn is_changed(&self, bucket: &str, desired: Option<bool>, block: Option<&PublicAccessBlockConfiguration>) -> Result<bool, Refusal> {
        let public = desired.unwrap_or_default();
        match self {
            Self::Switch(is_public) => Ok(*is_public != public),
            Self::Served(_) if desired == Some(false) => Err(Refusal::State("the custom domain serves it to everyone. Disable the domain first")),
            Self::Served(_) => Ok(false),
            Self::Policy(policy) => {
                let merged = merge_public_read(policy.as_ref(), bucket, public)?;
                let is_contested = desired == Some(false) && allows_anonymous(merged.as_ref().or(policy.as_ref()));
                (!is_contested).ok_or(CONTESTED)?;
                Ok(merged.is_some() || public && merge_public_access_block(block, false).is_some())
            }
        }
    }
}

// --- [VALUES] --------------------------------------------------------------------------

const CONTESTED: Refusal = Refusal::State("another statement of its policy already decides anonymous access");

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [POLICIES]

fn merge_public_read(current: Option<&Value>, bucket: &str, public: bool) -> Result<Option<Value>, Refusal> {
    let listed = statements(current).ok_or(Refusal::State("its policy holds no statements"))?;
    let is_owned = |statement: &Value| ManagedRule::PublicRead.names(statement.get("Sid").and_then(Value::as_str));
    let is_contested = public && listed.iter().any(|statement| !is_owned(statement) && is_anonymous(statement));
    (!is_contested).ok_or(CONTESTED)?;
    let desired = public.then(|| json!({ "Sid": ManagedRule::PublicRead.id(), "Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": format!("arn:aws:s3:::{bucket}/*") }));
    let merged = replace_managed(listed, is_owned, desired, PartialEq::eq).map(|statements| {
        let fields = current.and_then(Value::as_object).cloned().unwrap_or_else(|| Map::from_iter([("Version".to_owned(), "2012-10-17".into())]));
        iter::chain(fields, [("Statement".to_owned(), statements.into())]).collect()
    });
    Ok(merged)
}

fn allows_anonymous(policy: Option<&Value>) -> bool {
    let is_denial = |statement: &Value| statement.get("Effect").and_then(Value::as_str) == Some("Deny");
    statements(policy).unwrap_or_default().iter().any(|statement| is_anonymous(statement) && !is_denial(statement))
}

fn statements(policy: Option<&Value>) -> Option<&[Value]> {
    match policy.map(|policy| policy.get("Statement")) {
        None => Some(&[]),
        Some(Some(Value::Array(listed))) => Some(listed),
        Some(Some(alone @ Value::Object(_))) => Some(slice::from_ref(alone)),
        Some(_) => None,
    }
}

fn is_anonymous(statement: &Value) -> bool {
    let is_wildcard = |value: &Value| value.as_str() == Some("*") || value.as_array().is_some_and(|values| values.iter().any(|item| item.as_str() == Some("*")));
    statement.get("NotPrincipal").is_some() || statement.get("Principal").is_some_and(|principal| is_wildcard(principal) || principal.as_object().is_some_and(|types| types.values().any(is_wildcard)))
}

fn merge_public_access_block(current: Option<&PublicAccessBlockConfiguration>, are_blocked: bool) -> Option<PublicAccessBlockConfiguration> {
    let current = current.filter(|block| [block.block_public_policy, block.restrict_public_buckets].iter().any(|flag| flag.unwrap_or_default() != are_blocked))?;
    let desired = PublicAccessBlockConfiguration::builder().block_public_policy(are_blocked).restrict_public_buckets(are_blocked);
    Some(desired.set_block_public_acls(current.block_public_acls).set_ignore_public_acls(current.ignore_public_acls).build())
}

pub(super) fn merge_public_acls(current: Option<&PublicAccessBlockConfiguration>) -> Option<PublicAccessBlockConfiguration> {
    let current = current.cloned().unwrap_or_else(|| PublicAccessBlockConfiguration::builder().build());
    (current.ignore_public_acls != Some(true)).then_some(current).map(|mut block| {
        block.ignore_public_acls = Some(true);
        block
    })
}

// --- [REQUESTS]

impl Setting<ObjectStorage> for Option<Value> {
    async fn read(store: &ObjectStorage, bucket: &str) -> Result<Self, ProviderError> {
        const READ: &str = "read the bucket policy";
        if store.provider == Provider::Cloudflare {
            return Err(store.provider.refuse(bucket, Refusal::State("R2 states who reads a bucket in its own API, which `buckets::cloudflare::Buckets` calls")));
        }
        let answer = store.read(READ, store.s3.get_bucket_policy().bucket(bucket).send()).await?;
        answer.and_then(|answer| answer.policy).map(|text| parse(text.as_bytes())).transpose().map_err(ProviderError::sdk(store.provider, READ))
    }

    async fn write(self, store: &ObjectStorage, bucket: &str) -> Result<(), ProviderError> {
        match self.filter(|policy| statements(Some(policy)).is_some_and(|listed| !listed.is_empty())) {
            Some(policy) => store.write("write the bucket policy", store.s3.put_bucket_policy().bucket(bucket).policy(policy.to_string()).send()).await,
            None => store.write("delete the bucket policy", store.s3.delete_bucket_policy().bucket(bucket).send()).await,
        }
    }
}

impl Setting<ObjectStorage> for Option<PublicAccessBlockConfiguration> {
    async fn read(store: &ObjectStorage, bucket: &str) -> Result<Self, ProviderError> {
        let answer = store.read("read the bucket's public access block", store.s3.get_public_access_block().bucket(bucket).send()).await?;
        Ok(answer.and_then(|answer| answer.public_access_block_configuration))
    }

    async fn write(self, store: &ObjectStorage, bucket: &str) -> Result<(), ProviderError> {
        store.write("write the bucket's public access block", store.s3.put_public_access_block().bucket(bucket).set_public_access_block_configuration(self).send()).await
    }
}

impl ObjectStorage {
    pub(super) async fn set_public(&self, bucket: &str, public: bool) -> Result<(), ProviderError> {
        let merged = |policy: &Option<Value>| merge_public_read(policy.as_ref(), bucket, public).map(|merged| merged.map(Some));
        let remaining = if public { None } else { self.require(bucket, merged(&Option::<Value>::read(self, bucket).await?))? };
        let is_switching = public || remaining.is_some_and(|remaining| !allows_anonymous(remaining.as_ref()));
        let is_switched = match OptionFuture::from(is_switching.then(|| self.block_public_policies(bucket, !public))).await {
            Some(Err(error)) if !public && error.status() == Some(StatusCode::FORBIDDEN) => false,
            switched => switched.transpose()?.unwrap_or_default(),
        };
        revise(self, bucket, merged).await.map(drop).map_err(|error| if is_switched { error.unconfirmed() } else { error })
    }

    pub(super) async fn ignore_public_acls(&self, bucket: &str) -> Result<(), ProviderError> {
        revise(self, bucket, |block: &Option<PublicAccessBlockConfiguration>| Ok(merge_public_acls(block.as_ref()).map(Some))).await.map(drop)
    }

    async fn block_public_policies(&self, bucket: &str, are_blocked: bool) -> Result<bool, ProviderError> {
        match revise(self, bucket, |block: &Option<PublicAccessBlockConfiguration>| Ok(merge_public_access_block(block.as_ref(), are_blocked).map(Some))).await {
            Err(error) if is_unsupported(&error) => Ok(false),
            switched => switched,
        }
    }
}
