use core::iter;

use aws_sdk_s3::types::PublicAccessBlockConfiguration;
use futures::future::OptionFuture;
use http::StatusCode;
use serde_json::{Map, Value, json};
use zirbana_accounts::http::parse;
use zirbana_accounts::{Provider, ProviderError, Refusal, present};

use crate::client::{ObjectStorage, is_unsupported, settled};

// --- [VALUES] --------------------------------------------------------------------------

const STATEMENT: &str = "PublicRead";

pub(super) const CONTESTED: &str = "another statement of its policy already decides anonymous access";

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
            Self::Policy(policy) => is_open(policy.as_ref()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MERGING]

pub fn public_read(held: Option<&Value>, bucket: &str, public: bool, provider: Provider) -> Result<Option<Value>, ProviderError> {
    let refused = |reason| provider.refuse(bucket, Refusal::State(reason));
    let listed = statements(held).ok_or_else(|| refused("its policy holds no statements"))?;
    let (owned, others): (Vec<_>, Vec<_>) = listed.iter().partition(|statement| statement.get("Sid").and_then(Value::as_str) == Some(STATEMENT));
    let is_contested = public && others.iter().any(|statement| is_anonymous(statement));
    (!is_contested).ok_or_else(|| refused(CONTESTED))?;
    let wanted = public.then(|| json!({ "Sid": STATEMENT, "Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": format!("arn:aws:s3:::{bucket}/*") }));
    let merged = (!owned.into_iter().map(expanded).eq(wanted.as_ref().map(expanded))).then(|| {
        let fields = held.and_then(Value::as_object).cloned().unwrap_or_else(|| Map::from_iter([("Version".to_owned(), "2012-10-17".into())]));
        iter::chain(fields, [("Statement".to_owned(), others.into_iter().cloned().chain(wanted).collect())]).collect()
    });
    Ok(merged)
}

#[must_use]
pub fn public_policies(held: Option<&PublicAccessBlockConfiguration>, are_blocked: bool) -> Option<PublicAccessBlockConfiguration> {
    let held = held.filter(|block| [block.block_public_policy, block.restrict_public_buckets].iter().any(|flag| flag.unwrap_or_default() != are_blocked))?;
    let stated = PublicAccessBlockConfiguration::builder().block_public_policy(are_blocked).restrict_public_buckets(are_blocked);
    Some(stated.set_block_public_acls(held.block_public_acls).set_ignore_public_acls(held.ignore_public_acls).build())
}

pub(super) fn is_open(policy: Option<&Value>) -> bool { statements(policy).unwrap_or_default().iter().any(|statement| is_anonymous(statement) && !is_denial(statement)) }

fn statements(policy: Option<&Value>) -> Option<&[Value]> {
    match policy.map(|policy| policy.get("Statement")) {
        None => Some(&[]),
        Some(Some(Value::Array(listed))) => Some(listed),
        Some(Some(alone @ Value::Object(_))) => Some(core::slice::from_ref(alone)),
        Some(_) => None,
    }
}

fn is_denial(statement: &Value) -> bool { statement.get("Effect").and_then(Value::as_str) == Some("Deny") }

fn is_anonymous(statement: &Value) -> bool {
    let is_wildcard = |value: &Value| value.as_str() == Some("*") || value.as_array().is_some_and(|values| values.iter().any(|item| item.as_str() == Some("*")));
    statement.get("NotPrincipal").is_some() || statement.get("Principal").is_some_and(|principal| is_wildcard(principal) || principal.as_object().is_some_and(|types| types.values().any(is_wildcard)))
}

fn expanded(statement: &Value) -> Value {
    match statement {
        Value::Object(fields) => fields.iter().map(|(field, value)| (field.clone(), if field == "Principal" && value == "*" { json!({ "AWS": ["*"] }) } else { expanded(value) })).collect(),
        Value::String(text) => json!([text]),
        value => value.clone(),
    }
}

// --- [REQUESTS]

impl ObjectStorage {
    pub(super) async fn policy(&self, bucket: &str) -> Result<Option<Value>, ProviderError> {
        const READ: &str = "read the bucket policy";
        let answer = present(self.s3.get_bucket_policy().bucket(bucket).send().await.map_err(self.read_error(READ)))?;
        answer.and_then(|answer| answer.policy).map(|text| parse(text.as_bytes())).transpose().map_err(ProviderError::sdk(self.provider, READ))
    }

    pub(super) async fn public_access_block(&self, bucket: &str) -> Result<Option<PublicAccessBlockConfiguration>, ProviderError> {
        let answer = self.s3.get_public_access_block().bucket(bucket).send().await.map_err(self.read_error("read the bucket's public access block"));
        Ok(present(answer)?.and_then(|answer| answer.public_access_block_configuration))
    }

    pub(super) async fn set_public(&self, bucket: &str, public: bool) -> Result<(), ProviderError> {
        let merged = |held: &Option<Value>| public_read(held.as_ref(), bucket, public, self.provider);
        let is_blocked = if public { Some(false) } else { merged(&self.policy(bucket).await?)?.filter(|left| !is_open(Some(left))).map(|_| true) };
        let is_switched = match OptionFuture::from(is_blocked.map(|blocked| self.block_public_policies(bucket, blocked))).await {
            Some(Err(error)) if !public && error.status() == Some(StatusCode::FORBIDDEN) => false,
            switched => switched.transpose()?.unwrap_or_default(),
        };
        let write = async |stated: Option<Value>| match stated.filter(|policy| statements(Some(policy)).is_some_and(|listed| !listed.is_empty())) {
            Some(policy) => self.s3.put_bucket_policy().bucket(bucket).policy(policy.to_string()).send().await.map(drop).map_err(self.write_error("write the bucket policy")),
            None => self.s3.delete_bucket_policy().bucket(bucket).send().await.map(drop).map_err(self.write_error("delete the bucket policy")),
        };
        let written = settled(async || self.policy(bucket).await, |held: &Option<Value>| Ok(merged(held)?.map(Some)), write).await;
        written.map(drop).map_err(|error| if is_switched { error.unconfirmed() } else { error })
    }

    async fn block_public_policies(&self, bucket: &str, are_blocked: bool) -> Result<bool, ProviderError> {
        let read = async || match self.public_access_block(bucket).await {
            Err(error) if is_unsupported(&error) => Ok(None),
            block => block,
        };
        let write = async |stated: Option<PublicAccessBlockConfiguration>| {
            let request = self.s3.put_public_access_block().bucket(bucket).set_public_access_block_configuration(stated);
            request.send().await.map(drop).map_err(self.write_error("write the bucket's public access block"))
        };
        settled(read, |held: &Option<PublicAccessBlockConfiguration>| Ok(public_policies(held.as_ref(), are_blocked).map(Some)), write).await
    }
}
