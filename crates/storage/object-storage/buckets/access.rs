use serde::Serialize;
use serde_json::{Value, json};

use crate::client::ObjectStorage;
#[cfg(feature = "seaweedfs")]
use crate::errors::write_error;
use crate::errors::{StorageError, has_code, read_error};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicAccessBlock {
    pub block_public_acls: Option<bool>,
    pub ignore_public_acls: Option<bool>,
    pub block_public_policy: Option<bool>,
    pub restrict_public_buckets: Option<bool>,
}

impl PublicAccessBlock {
    pub(super) const OPEN: Self = Self { block_public_acls: Some(false), ignore_public_acls: Some(false), block_public_policy: Some(false), restrict_public_buckets: Some(false) };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyChange {
    Put(Value),
    Delete,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ObjectStorage {
    pub async fn policy(&self, bucket: &str) -> Result<Option<Value>, StorageError> {
        const OPERATION: &str = "GetBucketPolicy";
        match self.s3.get_bucket_policy().bucket(bucket).send().await {
            Ok(output) => {
                let text = output.policy.ok_or_else(|| StorageError::unreadable(OPERATION, bucket, "no policy"))?;
                decode(&text).map(Some).map_err(|source| StorageError::unreadable(OPERATION, bucket, source))
            }
            Err(error) if has_code(&error, "NoSuchBucketPolicy") => Ok(None),
            Err(error) => Err(read_error(OPERATION, bucket)(error)),
        }
    }

    #[cfg(feature = "seaweedfs")]
    pub(crate) async fn change_policy(&self, bucket: &str, change: &PolicyChange) -> Result<(), StorageError> {
        match change {
            PolicyChange::Put(document) => self.s3.put_bucket_policy().bucket(bucket).policy(document.to_string()).send().await.map(drop).map_err(write_error("PutBucketPolicy", bucket)),
            PolicyChange::Delete => self.s3.delete_bucket_policy().bucket(bucket).send().await.map(drop).map_err(write_error("DeleteBucketPolicy", bucket)),
        }
    }
}

pub fn public_read_change(current: Option<&Value>, bucket: &str, statement_id: &str, public: Option<bool>) -> Result<Option<PolicyChange>, StorageError> {
    let mut document = current.cloned().unwrap_or_else(|| json!({ "Version": "2012-10-17", "Statement": [] }));
    let unreported = || StorageError::unreadable("GetBucketPolicy", bucket, "a policy with no `Statement`");
    let field = document.get_mut("Statement").ok_or_else(unreported)?;
    let statements = match field.take() {
        Value::Array(statements) => Ok(statements),
        statement @ Value::Object(_) => Ok(vec![statement]),
        _ => Err(unreported()),
    }?;
    let is_owned = |statement: &Value| statement.get("Sid").and_then(Value::as_str) == Some(statement_id);
    let conflicts = |opens: bool| statements.iter().any(|statement| !is_owned(statement) && is_anonymous(statement) && (opens || statement.get("Effect").and_then(Value::as_str) != Some("Deny")));
    if public.is_some_and(conflicts) {
        return Err(StorageError::Refused { subject: bucket.to_owned(), reason: "another statement of its policy already decides anonymous access" });
    }
    let wanted = (public == Some(true)).then(|| json!({ "Sid": statement_id, "Effect": "Allow", "Principal": "*", "Action": "s3:GetObject", "Resource": format!("arn:aws:s3:::{bucket}/*") }));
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

fn is_anonymous(statement: &Value) -> bool {
    let is_wildcard = |value: &Value| value.as_str() == Some("*") || value.as_array().is_some_and(|values| values.iter().any(|item| item.as_str() == Some("*")));
    statement.get("NotPrincipal").is_some() || statement.get("Principal").is_some_and(|principal| is_wildcard(principal) || principal.as_object().is_some_and(|types| types.values().any(is_wildcard)))
}

pub(crate) fn decode(text: &str) -> Result<Value, serde_path_to_error::Error<serde_json::Error>> { serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(text)) }
