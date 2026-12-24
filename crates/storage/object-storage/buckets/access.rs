use aws_sdk_s3::types::PublicAccessBlockConfiguration;
use serde_json::{Value, json};
use zirbana_accounts::{Provider, ProviderError, Refusal};

use crate::client::{ObjectStorage, has_code};

// --- [VALUES] --------------------------------------------------------------------------

const STATEMENT: &str = "PublicRead";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    Policy(Option<Value>),
    Switch(bool),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyChange {
    Put(Value),
    Delete,
}

impl Access {
    #[must_use]
    pub fn is_public(&self) -> bool {
        match self {
            Self::Switch(is_public) => *is_public,
            Self::Policy(policy) => {
                let statements = policy.as_ref().and_then(|policy| policy.get("Statement"));
                let listed = statements.into_iter().flat_map(|field| field.as_array().map_or_else(|| core::slice::from_ref(field), Vec::as_slice));
                listed.into_iter().any(|statement| is_anonymous(statement) && !is_denial(statement))
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub(super) async fn policy(&self, bucket: &str) -> Result<Option<Value>, ProviderError> {
        const READ: &str = "read the bucket policy";
        match self.s3.get_bucket_policy().bucket(bucket).send().await {
            Err(error) if has_code(&error, "NoSuchBucketPolicy") => Ok(None),
            answer => answer.map_err(self.read_error(READ))?.policy.map(|text| decode(&text)).transpose().map_err(ProviderError::sdk(self.provider, READ)),
        }
    }

    pub(super) async fn change_policy(&self, bucket: &str, change: &PolicyChange) -> Result<(), ProviderError> {
        match change {
            PolicyChange::Put(document) => self.s3.put_bucket_policy().bucket(bucket).policy(document.to_string()).send().await.map(drop).map_err(self.write_error("write the bucket policy")),
            PolicyChange::Delete => self.s3.delete_bucket_policy().bucket(bucket).send().await.map(drop).map_err(self.write_error("delete the bucket policy")),
        }
    }

    pub(super) async fn public_access_block(&self, bucket: &str) -> Result<Option<PublicAccessBlockConfiguration>, ProviderError> {
        match self.s3.get_public_access_block().bucket(bucket).send().await {
            Err(error) if has_code(&error, "NoSuchPublicAccessBlockConfiguration") => Ok(None),
            answer => answer.map(|answer| answer.public_access_block_configuration).map_err(self.read_error("read the bucket's public access block")),
        }
    }
}

pub(super) fn public_read_change(current: Option<&Value>, bucket: &str, public: Option<bool>, provider: Provider) -> Result<Option<PolicyChange>, ProviderError> {
    let mut document = current.cloned().unwrap_or_else(|| json!({ "Version": "2012-10-17", "Statement": [] }));
    let unreported = || provider.refuse(bucket, Refusal::State("its policy holds no statements"));
    let field = document.get_mut("Statement").ok_or_else(unreported)?;
    let statements = match field.take() {
        Value::Array(statements) => Ok(statements),
        statement @ Value::Object(_) => Ok(vec![statement]),
        _ => Err(unreported()),
    }?;
    let is_owned = |statement: &Value| statement.get("Sid").and_then(Value::as_str) == Some(STATEMENT);
    let conflicts = |opens: bool| statements.iter().any(|statement| !is_owned(statement) && is_anonymous(statement) && (opens || !is_denial(statement)));
    (!public.is_some_and(conflicts)).ok_or_else(|| provider.refuse(bucket, Refusal::State("another statement of its policy already decides anonymous access")))?;
    let wanted = (public == Some(true)).then(|| json!({ "Sid": STATEMENT, "Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": format!("arn:aws:s3:::{bucket}/*") }));
    if statements.iter().filter(|statement| is_owned(statement)).eq(wanted.iter()) {
        return Ok(None);
    }
    let updated = statements.into_iter().filter(|statement| !is_owned(statement)).chain(wanted).collect::<Vec<_>>();
    Ok(Some(if updated.is_empty() {
        PolicyChange::Delete
    } else {
        *field = Value::Array(updated);
        PolicyChange::Put(document)
    }))
}

pub(super) fn opened(block: Option<&PublicAccessBlockConfiguration>) -> Option<PublicAccessBlockConfiguration> {
    let held = block.filter(|block| block.block_public_policy == Some(true) || block.restrict_public_buckets == Some(true))?;
    let open = PublicAccessBlockConfiguration::builder().block_public_policy(false).restrict_public_buckets(false);
    Some(open.set_block_public_acls(held.block_public_acls).set_ignore_public_acls(held.ignore_public_acls).build())
}

fn is_denial(statement: &Value) -> bool { statement.get("Effect").and_then(Value::as_str) == Some("Deny") }

fn is_anonymous(statement: &Value) -> bool {
    let is_wildcard = |value: &Value| value.as_str() == Some("*") || value.as_array().is_some_and(|values| values.iter().any(|item| item.as_str() == Some("*")));
    statement.get("NotPrincipal").is_some() || statement.get("Principal").is_some_and(|principal| is_wildcard(principal) || principal.as_object().is_some_and(|types| types.values().any(is_wildcard)))
}

pub(crate) fn decode(text: &str) -> Result<Value, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text)) }
