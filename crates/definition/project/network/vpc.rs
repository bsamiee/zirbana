use ipnet::IpNet;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::Subnet;
use crate::contract::{Role, builder};
use crate::machine::{Capacity, ProviderLocation, ProviderScope};
use crate::names::{Name, VariableName};
use crate::provider::{aws, azure, digitalocean, google};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "vpc", module: "zirbana", positional: vec!["name", "blocks"] })]
pub struct VirtualNetwork {
    pub name: Name,
    #[schemars(with = "Vec<IpNet>", length(min = 1), description = "Disjoint IPv4 or IPv6 CIDR blocks in this routing domain.")]
    pub blocks: NEVec<IpNet>,
    #[serde(default)]
    pub subnets: Vec<Subnet>,
    #[schemars(description = "Other networks in this environment with an explicit peering relationship. One declaration owns each pair.")]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<Name>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<NetworkProvider>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "The provider, account and location of a private network. Supply an existing network ID to adopt it.")]
pub enum NetworkProvider {
    #[serde(rename = "aws.vpc", rename_all = "camelCase")]
    #[schemars(transform = builder(&["region"]))]
    Aws {
        region: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        existing: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        credential: Option<VariableName>,
    },
    #[serde(rename = "azure.virtualNetwork", rename_all = "camelCase")]
    #[schemars(transform = builder(&["subscription", "resourceGroup", "region"]))]
    Azure {
        subscription: String,
        resource_group: String,
        region: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        existing: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        credential: Option<VariableName>,
    },
    #[serde(rename = "digitalocean.vpc", rename_all = "camelCase")]
    #[schemars(transform = builder(&["region"]))]
    Digitalocean {
        region: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        existing: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        credential: Option<VariableName>,
    },
    #[serde(rename = "google.vpc", rename_all = "camelCase")]
    #[schemars(transform = builder(&["project"]))]
    Google {
        project: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        existing: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        credential: Option<VariableName>,
    },
}

impl NetworkProvider {
    #[must_use]
    pub const fn credential(&self) -> &'static [&'static [&'static str]] {
        match self {
            Self::Aws { .. } => aws::CREDENTIAL,
            Self::Azure { .. } => azure::CREDENTIAL,
            Self::Digitalocean { .. } => digitalocean::CREDENTIAL,
            Self::Google { .. } => google::CREDENTIAL,
        }
    }

    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::Aws { credential, .. } | Self::Azure { credential, .. } | Self::Digitalocean { credential, .. } | Self::Google { credential, .. } => credential.as_ref(),
        }
    }

    #[must_use]
    pub fn hosts(&self, capacity: &Capacity) -> bool {
        capacity.provider_scope().is_some_and(|ProviderScope { credential, location }| {
            self.credential_scope() == credential
                && match (self, location) {
                    (Self::Aws { region, .. }, ProviderLocation::Aws { region: machine, .. }) => region == machine,
                    (Self::Azure { subscription, region, .. }, ProviderLocation::Azure { subscription: owner, region: machine, .. }) =>
                        subscription.eq_ignore_ascii_case(owner) && region.eq_ignore_ascii_case(machine),
                    (Self::Digitalocean { region, .. }, ProviderLocation::Digitalocean { region: machine }) => machine == Some(region.as_str()),
                    (Self::Google { project, .. }, ProviderLocation::Google { project: owner, .. }) => project == owner,
                    _ => false,
                }
        })
    }
}
