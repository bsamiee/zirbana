use std::borrow::Cow;

use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use url::Url;

use crate::errors::{InvalidValue, Refusal, Site};
use crate::names::VariableName;
use crate::network::Endpoint;
use crate::reference::{Origin, ResourceOptions, ZoneId};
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

// --- [VALUES] --------------------------------------------------------------------------

const AMAZON: &str = "amazonaws.com";
const BACKBLAZE: &str = "backblazeb2.com";
const GOOGLE: &str = "storage.googleapis.com";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STORES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Existing store for remote state or backups.")]
pub enum Store {
    #[serde(rename = "aws.s3")]
    #[schemars(description = "An existing Amazon S3 bucket.", transform = builder(&["bucket"]))]
    Aws(aws::S3),
    #[serde(rename = "cloudflare.r2")]
    #[schemars(description = "Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials.", transform = builder(&["bucket"]))]
    Cloudflare(AccountBucket),
    #[serde(rename = "backblaze.b2")]
    #[schemars(description = "Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials.", transform = builder(&["bucket"]))]
    Backblaze(AccountBucket),
    #[serde(rename = "google.storage")]
    #[schemars(description = "Existing Google Cloud Storage bucket for remote state. State and backups on it are unavailable.", transform = builder(&["bucket"]))]
    Google(AccountBucket),
    #[serde(rename = "azure.blob")]
    #[schemars(description = "Existing Azure Blob Storage container for remote state. State and backups on it are unavailable.", transform = builder(&["account", "container"]))]
    Azure(azure::Blob),
    #[serde(rename = "s3Compatible")]
    #[schemars(description = "Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`.", transform = builder(&["bucket"]))]
    Compatible(CompatibleBucket),
    #[serde(rename = "postgresStore")]
    #[schemars(description = "Existing PostgreSQL database for remote state. State on it is unavailable.", transform = builder(&["url"]))]
    Postgres(PostgresStore),
}

impl Store {
    #[must_use]
    pub fn supports_conditional_writes(&self) -> bool { self.location().0 != BACKBLAZE }

    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Aws(aws::S3 { bucket, .. })
            | Self::Cloudflare(AccountBucket { bucket, .. })
            | Self::Backblaze(AccountBucket { bucket, .. })
            | Self::Google(AccountBucket { bucket, .. })
            | Self::Compatible(CompatibleBucket { bucket, .. })
            | Self::Azure(azure::Blob { container: bucket, .. }) => bucket,
            Self::Postgres(value) => value.url.database(),
        }
    }

    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::Aws(aws::S3 { credential, .. })
            | Self::Cloudflare(AccountBucket { credential, .. })
            | Self::Backblaze(AccountBucket { credential, .. })
            | Self::Google(AccountBucket { credential, .. })
            | Self::Azure(azure::Blob { credential, .. })
            | Self::Compatible(CompatibleBucket { credential, .. })
            | Self::Postgres(PostgresStore { credential, .. }) => credential.as_ref(),
        }
    }

    pub(crate) fn location(&self) -> (Cow<'_, str>, &str) {
        let service = match self {
            Self::Aws(_) => AMAZON.into(),
            Self::Backblaze(_) => BACKBLAZE.into(),
            Self::Google(_) => GOOGLE.into(),
            Self::Cloudflare(value) => format!("cloudflare {}", value.credential.iter().format("")).into(),
            Self::Azure(value) => format!("{}.blob.core.windows.net", value.account).into(),
            Self::Compatible(CompatibleBucket { endpoint, .. }) => {
                let url = endpoint.as_ref();
                let owned =
                    [AMAZON, BACKBLAZE, GOOGLE].into_iter().find(|service| url.host_str().is_some_and(|host| host.strip_suffix(service).is_some_and(|above| above.is_empty() || above.ends_with('.'))));
                owned.map_or_else(|| url.as_str().trim_end_matches('/').into(), Cow::Borrowed)
            }
            Self::Postgres(value) => format!("{}:{}", value.url.0.host_str().unwrap_or_default(), value.url.0.port().unwrap_or(5432)).into(),
        };
        (service, self.name())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "S3Compatible")]
pub struct CompatibleBucket {
    pub bucket: String,
    pub endpoint: Endpoint,
    pub region: String,
    #[schemars(description = "Credential variable prefix for the S3-compatible store.")]
    pub credential: Option<VariableName> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "Existing bucket located by name in the provider account.")]
pub struct AccountBucket {
    #[schemars(description = "Provider-assigned bucket name.")]
    pub bucket: String,
    #[schemars(description = "Credential variable prefix for the bucket's account.")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PostgresStore {
    pub url: DatabaseUrl,
    #[schemars(description = "Credential variable prefix for the login's password.")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(with = "String", description = "PostgreSQL connection URI without a password, such as `postgresql://zirbana@state.internal/deployments?sslmode=verify-full`.")]
pub struct DatabaseUrl(Url);

impl DatabaseUrl {
    #[must_use]
    pub fn database(&self) -> &str { self.0.path().trim_start_matches('/') }
}

impl AsRef<Url> for DatabaseUrl {
    fn as_ref(&self) -> &Url { &self.0 }
}

impl core::str::FromStr for DatabaseUrl {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let refused = |found: String| InvalidValue::new("a PostgreSQL URI of a host and a database, with its password in the credential variables", found);
        let url = Url::parse(text).map_err(|reason| InvalidValue::new(format!("a PostgreSQL URI ({reason})"), text))?;
        let hidden = url.password().is_some() || url.query_pairs().any(|(name, _)| name == "password");
        match hidden {
            true => Err(refused(format!("{}://…", url.scheme()))),
            false if matches!(url.scheme(), "postgres" | "postgresql") && url.has_host() && url.path().len() > 1 => Ok(Self(url)),
            false => Err(refused(text.to_owned())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "Regional hosted object storage configuration for app buckets.")]
pub struct ObjectStorage {
    #[schemars(description = "Provider region for the bucket.")]
    pub region: String,
    #[schemars(description = "Credential variable prefix for the provider account.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential: Option<VariableName>,
}

// --- [DNS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "DNS zone at its provider. Without `existing` or `adopt`, the engine reads the zone the account serves for this domain.")]
#[serde(deny_unknown_fields)]
#[schemars(rename = "Zone")]
pub enum DnsZone {
    #[serde(rename = "cloudflare.zone")]
    #[schemars(description = "Cloudflare zone located by exact domain and optional account.", transform = builder(&["id"]))]
    Cloudflare(Zone<cloudflare::Zone>),
    #[serde(rename = "digitalocean.zone")]
    #[schemars(description = "DigitalOcean DNS zone in the account selected by the credentials.", transform = builder(&["id"]))]
    Digitalocean(Zone<digitalocean::Zone>),
    #[serde(rename = "aws.route53")]
    #[schemars(description = "Amazon Route 53 hosted zone. State its hosted zone ID as `existing` or `adopt`, as an account can hold several zones of one domain.", transform = builder(&["id"]))]
    Aws(Zone<aws::Zone>),
    #[serde(rename = "google.dns")]
    #[schemars(description = "Cloud DNS managed zone in its Google Cloud project. State the managed zone name or ID as `existing` or `adopt`.", transform = builder(&["id"]))]
    Google(Zone<google::Zone>),
    #[serde(rename = "azure.dns")]
    #[schemars(description = "A public Azure DNS zone in its subscription and resource group.", transform = builder(&["id"]))]
    Azure(Zone<azure::Zone>),
    #[serde(rename = "externalZone")]
    #[schemars(description = "Domain managed outside the engine. DNS records are observed through DNS queries.", transform = builder(&["id"]))]
    External {
        #[schemars(description = "Zone domain, serialized as `zone:<domain>`.", transform = Annotation::Identity)]
        id: ZoneId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "{At}Zone")]
pub struct Zone<At> {
    #[schemars(description = "Zone domain, serialized as `zone:<domain>`.", transform = Annotation::Identity)]
    pub id: ZoneId,
    #[serde(flatten)]
    pub at: At,
    pub credential: Option<VariableName>,
    #[serde(flatten)]
    pub origin: Origin,
    #[serde(flatten)]
    pub options: ResourceOptions,
}

impl DnsZone {
    #[must_use]
    pub const fn id(&self) -> &ZoneId {
        match self {
            Self::Cloudflare(Zone { id, .. })
            | Self::Digitalocean(Zone { id, .. })
            | Self::Aws(Zone { id, .. })
            | Self::Google(Zone { id, .. })
            | Self::Azure(Zone { id, .. })
            | Self::External { id } => id,
        }
    }

    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::Cloudflare(Zone { credential, .. })
            | Self::Digitalocean(Zone { credential, .. })
            | Self::Aws(Zone { credential, .. })
            | Self::Google(Zone { credential, .. })
            | Self::Azure(Zone { credential, .. }) => credential.as_ref(),
            Self::External { .. } => None,
        }
    }

    #[must_use]
    pub const fn managed(&self) -> Option<(&Origin, &ResourceOptions)> {
        match self {
            Self::Cloudflare(Zone { origin, options, .. })
            | Self::Digitalocean(Zone { origin, options, .. })
            | Self::Aws(Zone { origin, options, .. })
            | Self::Google(Zone { origin, options, .. })
            | Self::Azure(Zone { origin, options, .. }) => Some((origin, options)),
            Self::External { .. } => None,
        }
    }

    pub(crate) fn check(&self, at: &Site) -> Option<Refusal> {
        match self {
            Self::Aws(Zone { origin: Origin::Create, id, .. }) => Some(at.key("aws.route53").refuse(format!("needs the hosted zone ID of `{id}` as `existing` or `adopt`"))),
            Self::Google(Zone { origin: Origin::Create, id, .. }) => Some(at.key("google.dns").refuse(format!("needs the managed zone of `{id}` as `existing` or `adopt`"))),
            _ => None,
        }
    }
}
