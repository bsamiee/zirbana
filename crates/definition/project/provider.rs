use core::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::category::{Category, Served, Slot};
use crate::contract::builder;
use crate::names::VariableName;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[schemars(description = "A hosted service selected for an app resource or backend slot. Each regional service names the scope of its own provider.")]
pub enum Form {
    #[serde(rename = "aws.rds")]
    #[schemars(transform = builder(&[]))]
    AwsRds(aws::Rds),
    #[serde(rename = "azure.flexibleServer")]
    #[schemars(transform = builder(&[]))]
    AzurePostgres(azure::FlexibleServer),
    #[serde(rename = "google.cloudSql")]
    #[schemars(transform = builder(&[]))]
    GoogleCloudSql(google::CloudSql),
    #[serde(rename = "digitalocean.postgres")]
    #[schemars(transform = builder(&[]))]
    DigitaloceanPostgres(digitalocean::Postgres),
    #[serde(rename = "aws.objectStorage")]
    #[schemars(transform = builder(&[]))]
    AwsObjectStorage(aws::ObjectStorage),
    #[serde(rename = "digitalocean.spaces")]
    #[schemars(transform = builder(&[]))]
    DigitaloceanSpaces(digitalocean::Spaces),
    #[serde(rename = "cloudflare.r2")]
    #[schemars(description = "Cloudflare R2 for app object storage.", transform = builder(&[]))]
    CloudflareR2,
    #[serde(rename = "doppler.project")]
    #[schemars(description = "A Doppler project named for the backend with one config per environment.", transform = builder(&[]))]
    DopplerProject,
}

impl Form {
    #[must_use]
    pub const fn serves(&self) -> Served {
        match self {
            Self::AwsRds(_) | Self::AzurePostgres(_) | Self::GoogleCloudSql(_) | Self::DigitaloceanPostgres(_) => Served::Category(Category::RelationalDatabase),
            Self::AwsObjectStorage(_) | Self::DigitaloceanSpaces(_) | Self::CloudflareR2 => Served::Category(Category::ObjectStorage),
            Self::DopplerProject => Served::Slot(Slot::SecretStore),
        }
    }

    #[must_use]
    pub const fn credential(&self) -> &'static [&'static [&'static str]] {
        match self {
            Self::AwsRds(_) | Self::AwsObjectStorage(_) => aws::CREDENTIAL,
            Self::AzurePostgres(_) => azure::CREDENTIAL,
            Self::GoogleCloudSql(_) => google::CREDENTIAL,
            Self::DigitaloceanPostgres(_) => digitalocean::CREDENTIAL,
            Self::DigitaloceanSpaces(_) => digitalocean::SPACES_CREDENTIAL,
            Self::CloudflareR2 => cloudflare::R2_CREDENTIAL,
            Self::DopplerProject => doppler::CREDENTIAL,
        }
    }

    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::AwsRds(aws::Rds { credential, .. })
            | Self::AzurePostgres(azure::FlexibleServer { credential, .. })
            | Self::GoogleCloudSql(google::CloudSql { credential, .. })
            | Self::DigitaloceanPostgres(digitalocean::Postgres { credential, .. })
            | Self::AwsObjectStorage(aws::ObjectStorage { credential, .. })
            | Self::DigitaloceanSpaces(digitalocean::Spaces { credential, .. }) => credential.as_ref(),
            Self::CloudflareR2 | Self::DopplerProject => None,
        }
    }
}

impl fmt::Display for Form {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AwsRds(spec) => write!(f, "aws.rds {} in {}", spec.class, spec.region),
            Self::AzurePostgres(spec) => write!(f, "azure.flexibleServer {}/{} in {}/{}", spec.tier, spec.size, spec.subscription, spec.region),
            Self::GoogleCloudSql(spec) => write!(f, "google.cloudSql {} in {}/{}", spec.tier, spec.project, spec.region),
            Self::DigitaloceanPostgres(spec) => write!(f, "digitalocean.postgres {} in {}", spec.size, spec.region),
            Self::AwsObjectStorage(spec) => write!(f, "aws.objectStorage in {}", spec.region),
            Self::DigitaloceanSpaces(spec) => write!(f, "digitalocean.spaces in {}", spec.region),
            Self::CloudflareR2 => f.write_str("cloudflare.r2"),
            Self::DopplerProject => f.write_str("doppler.project"),
        }
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod aws;
pub mod azure;
pub mod backblaze;
pub mod cloudflare;
pub mod digitalocean;
pub mod doppler;
pub mod google;
pub mod hostinger;
pub mod incus;
pub mod tailscale;
