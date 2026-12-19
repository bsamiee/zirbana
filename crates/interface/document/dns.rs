use schemars::JsonSchema;
use serde::Deserialize;

use crate::{Role, ZoneId, aws, azure, builder, cloudflare, digitalocean, google};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[schemars(description = "An existing DNS zone named by its domain and the provider locator that owns it.")]
pub enum Zone {
    #[serde(rename = "cloudflare.zone")]
    #[schemars(description = "A Cloudflare zone, resolved by exact domain and optional account.", transform = builder(&["id"]))]
    Cloudflare(CloudflareZone),
    #[serde(rename = "digitalocean.zone")]
    #[schemars(description = "A DNS domain in the DigitalOcean account authorized by the credential.", transform = builder(&["id"]))]
    Digitalocean(DomainZone),
    #[serde(rename = "aws.route53")]
    #[schemars(description = "A Route 53 hosted zone, read by hosted zone ID with the AWS credential.", transform = builder(&["id"]))]
    Aws(Route53Zone),
    #[serde(rename = "google.dns")]
    #[schemars(description = "A Cloud DNS managed zone in its Google Cloud project.", transform = builder(&["id"]))]
    Google(GoogleDnsZone),
    #[serde(rename = "azure.dns")]
    #[schemars(description = "A public Azure DNS zone in its subscription and resource group.", transform = builder(&["id"]))]
    Azure(AzureDnsZone),
    #[serde(rename = "externalZone")]
    #[schemars(description = "An externally managed domain, observed through DNS without a provider credential.", transform = builder(&["id"]))]
    External(DomainZone),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DomainZone {
    #[schemars(description = "The identity of the zone, including its domain.", transform = Role::Identity)]
    pub id: ZoneId,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CloudflareZone {
    #[schemars(description = "The identity of the zone, including its domain.", transform = Role::Identity)]
    pub id: ZoneId,
    #[schemars(description = "The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain.")]
    pub account: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Route53Zone {
    #[schemars(description = "The identity of the zone, including its domain.", transform = Role::Identity)]
    pub id: ZoneId,
    #[schemars(description = "The Route 53 hosted zone ID, which distinguishes zones with the same domain.")]
    pub hosted_zone: String,
    #[schemars(description = "The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint.")]
    pub region: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoogleDnsZone {
    #[schemars(description = "The identity of the zone, including its domain.", transform = Role::Identity)]
    pub id: ZoneId,
    pub project: String,
    #[schemars(description = "The managed zone name or ID inside the project.")]
    pub managed_zone: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AzureDnsZone {
    #[schemars(description = "The identity of the zone, including its domain.", transform = Role::Identity)]
    pub id: ZoneId,
    pub subscription: String,
    pub resource_group: String,
}

impl Zone {
    #[must_use]
    pub const fn id(&self) -> &ZoneId {
        match self {
            Self::Cloudflare(CloudflareZone { id, .. })
            | Self::Digitalocean(DomainZone { id })
            | Self::Aws(Route53Zone { id, .. })
            | Self::Google(GoogleDnsZone { id, .. })
            | Self::Azure(AzureDnsZone { id, .. })
            | Self::External(DomainZone { id }) => id,
        }
    }

    #[must_use]
    pub const fn credential(&self) -> Option<&'static [&'static [&'static str]]> {
        match self {
            Self::Cloudflare(_) => Some(cloudflare::CREDENTIAL),
            Self::Digitalocean(_) => Some(digitalocean::CREDENTIAL),
            Self::Aws(_) => Some(aws::CREDENTIAL),
            Self::Google(_) => Some(google::CREDENTIAL),
            Self::Azure(_) => Some(azure::CREDENTIAL),
            Self::External(_) => None,
        }
    }
}
