use std::borrow::Cow;

use itertools::Itertools;
use schemars::JsonSchema;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use url::{Position, Url};

use crate::errors::{InvalidValue, Refusal, Site};
use crate::names::VariableName;
use crate::network::Endpoint;
use crate::reference::{Origin, ResourceOptions, ZoneId};
use crate::schema::{builder, record};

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

#[record(derive_more::Display)]
#[schemars(description = "Existing store for remote state or backups.")]
pub enum Store {
    #[serde(rename = "aws.s3")]
    #[schemars(description = "An existing Amazon S3 bucket.", transform = builder(&["bucket"]))]
    #[display("Amazon S3 bucket `{}`", _0.bucket)]
    Aws(aws::S3),
    #[serde(rename = "cloudflare.r2")]
    #[schemars(description = "Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials.", transform = builder(&["bucket"]))]
    #[display("Cloudflare R2 bucket `{}`", _0.bucket)]
    Cloudflare(AccountBucket),
    #[serde(rename = "backblaze.b2")]
    #[schemars(description = "Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials.", transform = builder(&["bucket"]))]
    #[display("Backblaze B2 bucket `{}`", _0.bucket)]
    Backblaze(AccountBucket),
    #[serde(rename = "google.storage")]
    #[schemars(description = "Existing Google Cloud Storage bucket.", transform = builder(&["bucket"]))]
    #[display("Google Cloud Storage bucket `{}`", _0.bucket)]
    Google(AccountBucket),
    #[serde(rename = "azure.blob")]
    #[schemars(description = "Existing Azure Blob Storage container.", transform = builder(&["account", "container"]))]
    #[display("Azure Blob Storage container `{}/{}`", _0.account, _0.container)]
    Azure(azure::Blob),
    #[serde(rename = "s3Compatible")]
    #[schemars(description = "Existing S3-compatible bucket. Remote state requires conditional `PutObject` with `If-Match` and `If-None-Match`.", transform = builder(&["bucket"]))]
    #[display("bucket `{}` of {}", _0.bucket, &_0.endpoint.as_ref()[Position::BeforeHost..Position::AfterPort])]
    Compatible(CompatibleBucket),
    #[serde(rename = "postgresStore")]
    #[schemars(description = "Existing PostgreSQL database for remote state. The engine keeps it in the table `state_records`.", transform = builder(&["url"]))]
    #[display("PostgreSQL database `{}`", _0.url)]
    Postgres(PostgresStore),
}

impl Store {
    #[must_use]
    pub fn supports_conditional_writes(&self) -> bool { self.location().0 != BACKBLAZE }

    #[must_use]
    pub fn name(&self) -> &str { self.located().1 }

    #[must_use]
    pub fn credential_scope(&self) -> Option<&VariableName> { self.located().2 }

    pub(crate) fn location(&self) -> (Cow<'_, str>, &str) {
        let (service, name, _) = self.located();
        (service, name)
    }

    fn located(&self) -> (Cow<'_, str>, &str, Option<&VariableName>) {
        let (service, name, credential) = match self {
            Self::Aws(store) => (AMAZON.into(), store.bucket.as_str(), &store.credential),
            Self::Backblaze(store) => (BACKBLAZE.into(), store.bucket.as_str(), &store.credential),
            Self::Google(store) => (GOOGLE.into(), store.bucket.as_str(), &store.credential),
            Self::Cloudflare(store) => (format!("cloudflare {}", store.credential.iter().format("")).into(), store.bucket.as_str(), &store.credential),
            Self::Azure(store) => (format!("{}.blob.core.windows.net", store.account).into(), store.container.as_str(), &store.credential),
            Self::Compatible(store) => {
                let url = store.endpoint.as_ref();
                let within = |service: &&str| url.host_str().and_then(|host| host.strip_suffix(service)).is_some_and(|above| above.is_empty() || above.ends_with('.'));
                let service = [AMAZON, BACKBLAZE, GOOGLE].into_iter().find(within).unwrap_or_else(|| url.as_str().trim_end_matches('/'));
                (service.into(), store.bucket.as_str(), &store.credential)
            }
            Self::Postgres(PostgresStore { url, credential }) => (format!("{}:{}", url.0.host_str().unwrap_or_default(), url.0.port().unwrap_or(5432)).into(), url.database(), credential),
        };
        (service, name, credential.as_ref())
    }
}

#[record]
#[schemars(rename = "S3Compatible")]
pub struct CompatibleBucket {
    pub bucket: String,
    pub endpoint: Endpoint,
    pub region: String,
    #[schemars(description = "Credential variable prefix for the S3-compatible store.")]
    pub credential: Option<VariableName> = None,
}

#[record]
#[schemars(description = "Existing bucket located by name in the provider account.")]
pub struct AccountBucket {
    #[schemars(description = "Provider-assigned bucket name.")]
    pub bucket: String,
    #[schemars(description = "Credential variable prefix for the bucket's account.")]
    pub credential: Option<VariableName> = None,
}

#[record]
pub struct PostgresStore {
    pub url: DatabaseUrl,
    #[schemars(description = "Credential variable prefix for the login's password.")]
    pub credential: Option<VariableName> = None,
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
        let shown = format!("{}://…", text.split_once("://").map_or("", |(scheme, _)| scheme));
        let url = Url::parse(text).map_err(|reason| InvalidValue::new(format!("a PostgreSQL URI ({reason})"), &*shown))?;
        let hidden = url.password().is_some() || url.query_pairs().any(|(name, _)| name == "password");
        let is_usable = !hidden && matches!(url.scheme(), "postgres" | "postgresql") && url.has_host() && url.path().len() > 1;
        is_usable.then_some(Self(url)).ok_or_else(|| InvalidValue::new("a PostgreSQL URI of a host and a database, with its password in the credential variables", shown))
    }
}

#[record(PartialOrd, Ord)]
#[schemars(description = "Regional hosted object storage configuration for app buckets.")]
pub struct ObjectStorage {
    #[schemars(description = "Provider region for the bucket.")]
    pub region: String,
    #[schemars(description = "Credential variable prefix for the provider account.")]
    pub credential: Option<VariableName> = None,
}

// --- [DNS]

#[record(PartialOrd, Ord)]
#[schemars(description = "DNS zone at its provider. Without `existing` or `adopt`, the engine reads the zone the account serves for this domain.")]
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
    External { id: ZoneId },
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "{At}")]
pub struct Zone<At> {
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
    pub const fn id(&self) -> &ZoneId { self.parts().0 }

    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> { self.parts().1 }

    #[must_use]
    pub const fn managed(&self) -> Option<(&Origin, &ResourceOptions)> { self.parts().2 }

    #[must_use]
    pub const fn chooses_ttl(&self) -> bool { matches!(self, Self::Cloudflare(_) | Self::External { .. }) }

    const fn parts(&self) -> (&ZoneId, Option<&VariableName>, Option<(&Origin, &ResourceOptions)>) {
        match self {
            Self::Cloudflare(Zone { id, credential, origin, options, .. })
            | Self::Digitalocean(Zone { id, credential, origin, options, .. })
            | Self::Aws(Zone { id, credential, origin, options, .. })
            | Self::Google(Zone { id, credential, origin, options, .. })
            | Self::Azure(Zone { id, credential, origin, options, .. }) => (id, credential.as_ref(), Some((origin, options))),
            Self::External { id } => (id, None, None),
        }
    }

    pub(crate) fn check(&self, at: &Site) -> Option<Refusal> {
        let tag = match self {
            Self::Aws(Zone { origin: Origin::Create, .. }) => "aws.route53",
            Self::Google(Zone { origin: Origin::Create, .. }) => "google.dns",
            _ => return None,
        };
        Some(at.key(tag).refuse(format!("needs the provider's own ID of `{}` as `existing` or `adopt`", self.id())))
    }
}
