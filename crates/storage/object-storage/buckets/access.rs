use core::iter;

use aws_sdk_s3::types::PublicAccessBlockConfiguration;
use futures::future::OptionFuture;
use http::StatusCode;
use serde_json::{Map, Value, json};
use zirbana_accounts::{Provider, ProviderError, Refusal, http::parse};

use super::replace_managed;
use crate::s3::{ObjectStorage, is_unsupported};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const CONTESTED: Refusal = Refusal::State("another statement of its policy already decides anonymous access");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    Policy(Option<Value>),
    Switch(bool),
    Served(String),
}

impl Access {
    #[must_use]
    pub fn is_public(&self) -> bool {
        match self {
            Self::Switch(is_public) => *is_public,
            Self::Served(_) => true,
            Self::Policy(policy) => allows_anonymous(policy.as_ref()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MERGING]

pub fn merge_public_read(held: Option<&Value>, bucket: &str, public: bool) -> Result<Option<Value>, Refusal> {
    const STATEMENT: &str = "PublicRead";
    let listed = statements(held).ok_or(Refusal::State("its policy holds no statements"))?;
    let is_owned = |statement: &Value| statement.get("Sid").and_then(Value::as_str) == Some(STATEMENT);
    let is_contested = public && listed.iter().any(|statement| !is_owned(statement) && is_anonymous(statement));
    (!is_contested).ok_or(CONTESTED)?;
    let stated = public.then(|| json!({ "Sid": STATEMENT, "Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": format!("arn:aws:s3:::{bucket}/*") }));
    let merged = replace_managed(listed, is_owned, stated, PartialEq::eq).map(|statements| {
        let fields = held.and_then(Value::as_object).cloned().unwrap_or_else(|| Map::from_iter([("Version".to_owned(), "2012-10-17".into())]));
        iter::chain(fields, [("Statement".to_owned(), statements.into())]).collect()
    });
    Ok(merged)
}

#[must_use]
pub fn merge_public_access_block(held: Option<&PublicAccessBlockConfiguration>, are_blocked: bool) -> Option<PublicAccessBlockConfiguration> {
    let held = held.filter(|block| [block.block_public_policy, block.restrict_public_buckets].iter().any(|flag| flag.unwrap_or_default() != are_blocked))?;
    let stated = PublicAccessBlockConfiguration::builder().block_public_policy(are_blocked).restrict_public_buckets(are_blocked);
    Some(stated.set_block_public_acls(held.block_public_acls).set_ignore_public_acls(held.ignore_public_acls).build())
}

pub(super) fn allows_anonymous(policy: Option<&Value>) -> bool {
    let is_denial = |statement: &Value| statement.get("Effect").and_then(Value::as_str) == Some("Deny");
    statements(policy).unwrap_or_default().iter().any(|statement| is_anonymous(statement) && !is_denial(statement))
}

fn statements(policy: Option<&Value>) -> Option<&[Value]> {
    match policy.map(|policy| policy.get("Statement")) {
        None => Some(&[]),
        Some(Some(Value::Array(listed))) => Some(listed),
        Some(Some(alone @ Value::Object(_))) => Some(core::slice::from_ref(alone)),
        Some(_) => None,
    }
}

fn is_anonymous(statement: &Value) -> bool {
    let is_wildcard = |value: &Value| value.as_str() == Some("*") || value.as_array().is_some_and(|values| values.iter().any(|item| item.as_str() == Some("*")));
    statement.get("NotPrincipal").is_some() || statement.get("Principal").is_some_and(|principal| is_wildcard(principal) || principal.as_object().is_some_and(|types| types.values().any(is_wildcard)))
}

// --- [REQUESTS]

impl ObjectStorage {
    pub(super) async fn policy(&self, bucket: &str) -> Result<Option<Value>, ProviderError> {
        const READ: &str = "read the bucket policy";
        if self.provider == Provider::Cloudflare {
            return Err(self.provider.refuse(bucket, Refusal::State("R2 states who reads a bucket in its own API, which `buckets::cloudflare::Buckets` calls")));
        }
        let answer = self.read(READ, self.s3.get_bucket_policy().bucket(bucket).send()).await?;
        answer.and_then(|answer| answer.policy).map(|text| parse(text.as_bytes())).transpose().map_err(ProviderError::sdk(self.provider, READ))
    }

    pub(super) async fn public_access_block(&self, bucket: &str) -> Result<Option<PublicAccessBlockConfiguration>, ProviderError> {
        let answer = self.read("read the bucket's public access block", self.s3.get_public_access_block().bucket(bucket).send()).await?;
        Ok(answer.and_then(|answer| answer.public_access_block_configuration))
    }

    pub(super) async fn set_public(&self, bucket: &str, public: bool) -> Result<(), ProviderError> {
        let merged = |held: &Option<Value>| merge_public_read(held.as_ref(), bucket, public).map(|merged| merged.map(Some));
        let left = if public { None } else { merged(&self.policy(bucket).await?).map_err(|refusal| self.provider.refuse(bucket, refusal))? };
        let is_switching = public || left.is_some_and(|left| !allows_anonymous(left.as_ref()));
        let is_switched = match OptionFuture::from(is_switching.then(|| self.block_public_policies(bucket, !public))).await {
            Some(Err(error)) if !public && error.status() == Some(StatusCode::FORBIDDEN) => false,
            switched => switched.transpose()?.unwrap_or_default(),
        };
        let write = async |stated: Option<Value>| match stated.filter(|policy| statements(Some(policy)).is_some_and(|listed| !listed.is_empty())) {
            Some(policy) => self.write("write the bucket policy", self.s3.put_bucket_policy().bucket(bucket).policy(policy.to_string()).send()).await,
            None => self.write("delete the bucket policy", self.s3.delete_bucket_policy().bucket(bucket).send()).await,
        };
        let written = self.reconcile(bucket, || self.policy(bucket), merged, write).await;
        written.map(drop).map_err(|error| if is_switched { error.unconfirmed() } else { error })
    }

    async fn block_public_policies(&self, bucket: &str, are_blocked: bool) -> Result<bool, ProviderError> {
        let read = async || match self.public_access_block(bucket).await {
            Err(error) if is_unsupported(&error) => Ok(None),
            block => block,
        };
        let merged = |held: &Option<PublicAccessBlockConfiguration>| Ok(merge_public_access_block(held.as_ref(), are_blocked).map(Some));
        let write = |stated| self.write("write the bucket's public access block", self.s3.put_public_access_block().bucket(bucket).set_public_access_block_configuration(stated).send());
        self.reconcile(bucket, read, merged, write).await
    }
}
