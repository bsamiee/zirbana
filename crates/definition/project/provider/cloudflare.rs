use crate::names::VariableName;
use crate::provider::ProviderName;
use crate::reference::{Origin, ResourceOptions};
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(rename = "cloudflare.Tunnel", description = "Publish the route through a Cloudflare tunnel.")]
pub struct Tunnel {
    #[schemars(description = "Enable Cloudflare caching where the origin's response permits it.")]
    pub cache: bool = false,
    #[schemars(description = "Credential prefix for the account managing this tunnel.")]
    pub credential: Option<VariableName> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "cloudflare.Zone")]
pub struct Zone {
    #[schemars(description = "The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain.")]
    pub account: Option<ProviderName> = None,
}
