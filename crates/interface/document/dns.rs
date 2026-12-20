use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contract::{Role, builder};
use crate::identity::ZoneId;
use crate::names::VariableName;
use crate::provider::{aws, azure, cloudflare, digitalocean, google};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "An existing DNS zone named by its domain and the provider locator that owns it.")]
pub enum Zone {
    #[serde(rename = "cloudflare.zone")]
    #[schemars(description = "A Cloudflare zone, resolved by exact domain and optional account.", transform = builder(&["id"]))]
    Cloudflare(CloudflareZone),
    #[serde(rename = "digitalocean.zone")]
    #[schemars(description = "A DNS domain in the DigitalOcean account authorized by the credential.", transform = builder(&["id"]))]
    Digitalocean(DigitaloceanZone),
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
    External {
        #[schemars(description = "The identity of the zone, including its domain.", transform = Role::Identity)]
        id: ZoneId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DigitaloceanZone {
    #[schemars(transform = Role::Identity)]
    pub id: ZoneId,
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CloudflareZone {
    #[schemars(description = "The identity of the zone, including its domain.", transform = Role::Identity)]
    pub id: ZoneId,
    #[schemars(description = "The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain.")]
    pub account: Option<String>,
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Route53Zone {
    #[schemars(description = "The identity of the zone, including its domain.", transform = Role::Identity)]
    pub id: ZoneId,
    #[schemars(description = "The Route 53 hosted zone ID, which distinguishes zones with the same domain.")]
    pub hosted_zone: String,
    #[schemars(description = "The AWS region used to select the Route 53 endpoint. Omit it for the standard US East endpoint.")]
    pub region: Option<String>,
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GoogleDnsZone {
    #[schemars(description = "The identity of the zone, including its domain.", transform = Role::Identity)]
    pub id: ZoneId,
    pub project: String,
    #[schemars(description = "The managed zone name or ID inside the project.")]
    pub managed_zone: String,
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AzureDnsZone {
    #[schemars(description = "The identity of the zone, including its domain.", transform = Role::Identity)]
    pub id: ZoneId,
    pub subscription: String,
    pub resource_group: String,
    pub credential: Option<VariableName>,
}

impl Zone {
    #[must_use]
    pub const fn id(&self) -> &ZoneId {
        match self {
            Self::Cloudflare(CloudflareZone { id, .. })
            | Self::Digitalocean(DigitaloceanZone { id, .. })
            | Self::Aws(Route53Zone { id, .. })
            | Self::Google(GoogleDnsZone { id, .. })
            | Self::Azure(AzureDnsZone { id, .. })
            | Self::External { id } => id,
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
            Self::External { .. } => None,
        }
    }

    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::Cloudflare(CloudflareZone { credential, .. })
            | Self::Digitalocean(DigitaloceanZone { credential, .. })
            | Self::Aws(Route53Zone { credential, .. })
            | Self::Google(GoogleDnsZone { credential, .. })
            | Self::Azure(AzureDnsZone { credential, .. }) => credential.as_ref(),
            Self::External { .. } => None,
        }
    }
}
