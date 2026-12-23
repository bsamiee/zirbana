use std::collections::BTreeMap;

use aws_sdk_iam::types::StatusType;
use serde_json::{Value, json};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Identity {
    pub keys: BTreeMap<String, StatusType>,
    pub policy: Option<Value>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn bucket_policy(bucket: &str, append_only: bool) -> Value {
    let actions: &[&str] = if append_only {
        &["s3:GetObject", "s3:PutObject", "s3:ListBucket"]
    } else {
        &["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:ListBucket", "s3:GetObjectTagging", "s3:PutObjectTagging"]
    };
    json!({ "Version": "2012-10-17", "Statement": [{ "Effect": "Allow", "Action": actions, "Resource": [format!("arn:aws:s3:::{bucket}"), format!("arn:aws:s3:::{bucket}/*")] }] })
}
