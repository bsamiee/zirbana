use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::names::VariableName;
use crate::network::Endpoint;
use crate::reference::ZoneId;
use crate::schema::{Annotation, builder};

// --- [MODULES] -------------------------------------------------------------------------

pub mod aws;
pub mod azure;
pub mod cloudflare;
pub mod digitalocean;
pub mod github;
pub mod google;
pub mod hostinger;
pub mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [BUCKETS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "An existing bucket at the named provider.")]
#[schemars(rename = "Bucket")]
pub enum ExistingBucket {
    #[serde(rename = "backblaze.b2")]
    #[schemars(description = "A bucket of Backblaze B2, in the region its key's account fixes, which holds a backup alone and serves no app's object storage. \
        Its name takes 6 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, never starting `b2-`, unique across every account.")]
    #[schemars(transform = Annotation::Builder { name: "b2", module: "zirbana/backblaze", positional: vec!["bucket"] })]
    Backblaze(AccountBucket),
    #[serde(rename = "cloudflare.r2")]
    #[schemars(description = "A bucket of Cloudflare R2, reached with native S3 credentials. \
        Its name takes 3 to 63 lowercase letters, digits, and hyphens, with no hyphen at either end, unique within its account.")]
    #[schemars(transform = Annotation::Builder { name: "r2", module: "zirbana/cloudflare", positional: vec!["bucket"] })]
    Cloudflare(AccountBucket),
    #[serde(rename = "aws.s3")]
    #[schemars(description = "An existing Amazon S3 bucket.")]
    #[schemars(transform = Annotation::Builder { name: "s3", module: "zirbana/aws", positional: vec!["bucket"] })]
    Aws(aws::S3),
    #[serde(rename = "s3.compatible")]
    #[schemars(description = "An existing S3-compatible bucket whose store honors PutObject If-Match and If-None-Match.")]
    #[schemars(transform = Annotation::Builder { name: "s3Compatible", module: "zirbana", positional: vec!["bucket"] })]
    Compatible(CompatibleBucket),
}

impl ExistingBucket {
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
            Self::Backblaze(value) | Self::Cloudflare(value) => &value.bucket,
            Self::Aws(value) => &value.bucket,
            Self::Compatible(value) => &value.bucket,
        }
    }

    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::Backblaze(value) | Self::Cloudflare(value) => value.credential.as_ref(),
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
#[schemars(rename = "S3Compatible")]
pub struct CompatibleBucket {
    pub bucket: String,
    pub endpoint: Endpoint,
    pub region: String,
    #[schemars(description = "Prefix for this bucket's S3 credentials.")]
    pub credential: Option<VariableName> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "An existing bucket its provider finds by name in the credential's account.")]
pub struct AccountBucket {
    #[schemars(description = "Name of the bucket, held as written for its provider to refuse.")]
    pub bucket: String,
    #[schemars(description = "Prefix of the credential variables for this account.")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "Object storage a provider hosts for apps in one region.")]
pub struct ObjectStorage {
    #[schemars(description = "The provider's name of the region.")]
    pub region: String,
    #[schemars(description = "Prefix of the credential variables for this account.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<VariableName>,
}

// --- [DNS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "An existing DNS zone named by its domain and the provider locator that owns it.")]
#[schemars(rename = "Zone")]
pub enum DnsZone {
    #[serde(rename = "cloudflare.zone")]
    #[schemars(description = "A Cloudflare zone, resolved by exact domain and optional account.", transform = builder(&["id"]))]
    Cloudflare(cloudflare::Zone),
    #[serde(rename = "digitalocean.zone")]
    #[schemars(description = "A DNS domain in the DigitalOcean account authorized by the credential.", transform = builder(&["id"]))]
    Digitalocean(digitalocean::Zone),
    #[serde(rename = "aws.route53")]
    #[schemars(description = "A Route 53 hosted zone, read by hosted zone ID with the AWS credential.", transform = builder(&["id"]))]
    Aws(aws::Route53Zone),
    #[serde(rename = "google.dns")]
    #[schemars(description = "A Cloud DNS managed zone in its Google Cloud project.", transform = builder(&["id"]))]
    Google(google::DnsZone),
    #[serde(rename = "azure.dns")]
    #[schemars(description = "A public Azure DNS zone in its subscription and resource group.", transform = builder(&["id"]))]
    Azure(azure::DnsZone),
    #[serde(rename = "externalZone")]
    #[schemars(description = "An externally managed domain, observed through DNS without a provider credential.", transform = builder(&["id"]))]
    External {
        #[schemars(description = "The identity of the zone, including its domain.", transform = Annotation::Identity)]
        id: ZoneId,
    },
}

impl DnsZone {
    #[must_use]
    pub const fn id(&self) -> &ZoneId {
        match self {
            Self::Cloudflare(cloudflare::Zone { id, .. })
            | Self::Digitalocean(digitalocean::Zone { id, .. })
            | Self::Aws(aws::Route53Zone { id, .. })
            | Self::Google(google::DnsZone { id, .. })
            | Self::Azure(azure::DnsZone { id, .. })
            | Self::External { id } => id,
        }
    }

    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::Cloudflare(cloudflare::Zone { credential, .. })
            | Self::Digitalocean(digitalocean::Zone { credential, .. })
            | Self::Aws(aws::Route53Zone { credential, .. })
            | Self::Google(google::DnsZone { credential, .. })
            | Self::Azure(azure::DnsZone { credential, .. }) => credential.as_ref(),
            Self::External { .. } => None,
        }
    }
}
