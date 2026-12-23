use core::num::NonZero;
use std::borrow::Cow;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contract::Role;
use crate::measure::Duration;
use crate::names::VariableName;
use crate::network::Endpoint;
use crate::provider::{aws, backblaze, cloudflare};
use crate::secret::credential_variable;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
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
    pub const S3_ACCESS_KEY: &'static str = "S3_ACCESS_KEY_ID";
    pub const S3_SECRET_KEY: &'static str = "S3_SECRET_ACCESS_KEY";
    pub const S3_SESSION_TOKEN: &'static str = "S3_SESSION_TOKEN";
    pub const S3_CREDENTIAL: &'static [&'static [&'static str]] = &[&[Self::S3_ACCESS_KEY, Self::S3_SECRET_KEY]];

    #[must_use]
    pub const fn supports_conditional_writes(&self) -> bool {
        match self {
            Self::Aws(_) | Self::Cloudflare(_) | Self::Compatible(_) => true,
            Self::Backblaze(_) => false,
        }
    }

    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Backblaze(value) => &value.bucket,
            Self::Cloudflare(value) => &value.bucket,
            Self::Aws(value) => &value.bucket,
            Self::Compatible(value) => &value.bucket,
        }
    }

    #[must_use]
    pub const fn session_token(&self) -> Option<&'static str> {
        match self {
            Self::Backblaze(_) => None,
            Self::Cloudflare(_) => Some(cloudflare::SESSION_TOKEN),
            Self::Aws(_) => Some(aws::SESSION_TOKEN),
            Self::Compatible(_) => Some(Self::S3_SESSION_TOKEN),
        }
    }

    pub fn variables(&self) -> impl Iterator<Item = Cow<'_, str>> {
        let scope = self.credential_scope();
        self.credential().iter().flat_map(|set| set.iter().copied()).chain(self.session_token()).map(move |key| credential_variable(scope, key))
    }

    #[must_use]
    pub const fn credential(&self) -> &'static [&'static [&'static str]] {
        match self {
            Self::Backblaze(_) => backblaze::CREDENTIAL,
            Self::Cloudflare(_) => cloudflare::R2_CREDENTIAL,
            Self::Aws(_) => aws::CREDENTIAL,
            Self::Compatible(_) => Self::S3_CREDENTIAL,
        }
    }

    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::Backblaze(value) => value.credential.as_ref(),
            Self::Cloudflare(value) => value.credential.as_ref(),
            Self::Aws(value) => value.credential.as_ref(),
            Self::Compatible(value) => value.credential.as_ref(),
        }
    }

    pub(crate) fn same_bucket(&self, other: &Self) -> bool {
        self.name() == other.name()
            && match (self, other) {
                (Self::Backblaze(_), Self::Backblaze(_)) | (Self::Aws(_), Self::Aws(_)) => true,
                (Self::Cloudflare(left), Self::Cloudflare(right)) => left.credential == right.credential,
                (Self::Compatible(left), Self::Compatible(right)) => {
                    let (first, second) = (left.endpoint.as_ref(), right.endpoint.as_ref());
                    first.scheme() == second.scheme()
                        && first.host() == second.host()
                        && first.port_or_known_default() == second.port_or_known_default()
                        && first.path().trim_end_matches('/') == second.path().trim_end_matches('/')
                        && first.query() == second.query()
                }
                _ => false,
            }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "AwsS3")]
pub struct AwsBucket {
    pub bucket: String,
    #[schemars(description = "AWS region. When omitted the AWS SDK resolves the region.")]
    pub region: Option<String>,
    #[schemars(description = "Prefix for this bucket's AWS credentials.")]
    pub credential: Option<VariableName> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "S3Compatible")]
pub struct CompatibleBucket {
    pub bucket: String,
    pub endpoint: Endpoint,
    pub region: String,
    #[schemars(description = "Prefix for this bucket's S3 credentials.")]
    pub credential: Option<VariableName> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "An explicit schedule and retention policy for database recovery copies in the selected bucket.")]
pub struct BackupPolicy {
    #[schemars(description = "Time between scheduled backup attempts for one database.")]
    pub every: Duration,
    #[schemars(description = "Number of completed recovery copies kept for each database.")]
    pub keep: NonZero<usize>,
}
