use core::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Category, Served, Slot, builder};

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

impl fmt::Display for Form {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AwsRds(aws::Rds { region, class }) => write!(f, "aws.rds {class} in {region}"),
            Self::AzurePostgres(azure::FlexibleServer { subscription, region, tier, size }) => write!(f, "azure.flexibleServer {tier}/{size} in {subscription}/{region}"),
            Self::GoogleCloudSql(google::CloudSql { project, region, tier }) => write!(f, "google.cloudSql {tier} in {project}/{region}"),
            Self::DigitaloceanPostgres(digitalocean::Postgres { region, size }) => write!(f, "digitalocean.postgres {size} in {region}"),
            Self::AwsObjectStorage(aws::ObjectStorage { region }) => write!(f, "aws.objectStorage in {region}"),
            Self::DigitaloceanSpaces(digitalocean::Spaces { region }) => write!(f, "digitalocean.spaces in {region}"),
            Self::CloudflareR2 => f.write_str("cloudflare.r2"),
            Self::DopplerProject => f.write_str("doppler.project"),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct HostedForm {
    pub serves: Served,
    pub credential: &'static [&'static [&'static str]],
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn hosted(form: &Form) -> HostedForm {
    let database = Served::Category(Category::RelationalDatabase);
    let storage = Served::Category(Category::ObjectStorage);
    let (serves, credential) = match form {
        Form::AwsRds(_) => (database, aws::CREDENTIAL),
        Form::AzurePostgres(_) => (database, azure::CREDENTIAL),
        Form::GoogleCloudSql(_) => (database, google::CREDENTIAL),
        Form::DigitaloceanPostgres(_) => (database, digitalocean::CREDENTIAL),
        Form::AwsObjectStorage(_) => (storage, aws::CREDENTIAL),
        Form::DigitaloceanSpaces(_) => (storage, digitalocean::SPACES_CREDENTIAL),
        Form::CloudflareR2 => (storage, cloudflare::R2_CREDENTIAL),
        Form::DopplerProject => (Served::Slot(Slot::SecretStore), doppler::CREDENTIAL),
    };
    HostedForm { serves, credential }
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
pub mod tailscale;
