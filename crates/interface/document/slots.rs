use schemars::JsonSchema;
use serde::Deserialize;

use crate::{Role, aws, backblaze, cloudflare};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "An existing bucket at the named provider.")]
pub enum Bucket {
    #[serde(rename = "backblaze.b2")]
    #[schemars(description = "A bucket of Backblaze B2, which holds a backup alone and serves no app's object storage.")]
    #[schemars(transform = Role::Builder { name: "b2", module: "zirbana/backblaze", positional: vec!["bucket"] })]
    Backblaze(backblaze::B2),
    #[serde(rename = "cloudflare.r2")]
    #[schemars(description = "A bucket of Cloudflare R2.")]
    #[schemars(transform = Role::Builder { name: "r2", module: "zirbana/cloudflare", positional: vec!["bucket"] })]
    Cloudflare(cloudflare::R2),
    #[serde(rename = "aws.s3")]
    #[schemars(description = "An existing Amazon S3 bucket.")]
    #[schemars(transform = Role::Builder { name: "s3", module: "zirbana/aws", positional: vec!["bucket"] })]
    Aws(AwsBucket),
    #[serde(rename = "s3.compatible")]
    #[schemars(description = "An existing S3-compatible bucket whose store honors PutObject If-Match and If-None-Match.")]
    #[schemars(transform = Role::Builder { name: "s3Compatible", module: "zirbana", positional: vec!["bucket"] })]
    Compatible(CompatibleBucket),
}

impl Bucket {
    pub const S3_CREDENTIAL: &'static [&'static [&'static str]] = &[&["S3_ACCESS_KEY_ID", "S3_SECRET_ACCESS_KEY"]];

    #[must_use]
    pub const fn credential(&self) -> &'static [&'static [&'static str]] {
        match self {
            Self::Backblaze(_) => backblaze::CREDENTIAL,
            Self::Cloudflare(_) => cloudflare::R2_CREDENTIAL,
            Self::Aws(_) => aws::CREDENTIAL,
            Self::Compatible(_) => Self::S3_CREDENTIAL,
        }
    }

    pub(crate) fn same_bucket(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Backblaze(left), Self::Backblaze(right)) => left.bucket == right.bucket,
            (Self::Cloudflare(left), Self::Cloudflare(right)) => left.bucket == right.bucket,
            (Self::Aws(left), Self::Aws(right)) => left.bucket == right.bucket,
            (Self::Compatible(left), Self::Compatible(right)) => left.bucket == right.bucket && left.endpoint.trim_end_matches('/') == right.endpoint.trim_end_matches('/'),
            _ => false,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "AwsS3")]
pub struct AwsBucket {
    pub bucket: String,
    #[schemars(description = "AWS region. When omitted the AWS SDK resolves the region.")]
    pub region: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "S3Compatible")]
pub struct CompatibleBucket {
    pub bucket: String,
    pub endpoint: String,
    pub region: String,
}
