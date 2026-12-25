#![expect(clippy::empty_enums, reason = "Serde derives an enum of its fields for a record that takes no option")]

use crate::machine::{AssetOption, Login, Offering, ProviderLocation, ProviderScope};
use crate::names::VariableName;
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(PartialOrd, Ord)]
#[schemars(rename = "digitalocean.Droplet", description = "A Droplet size and region. Without `image`, the plan prices the offering and creates nothing.")]
pub struct Droplet {
    #[schemars(description = "The size slug of the Droplet.")]
    pub size: String,
    #[schemars(description = "A region slug. Omit it to discover the size in every offered region. Required with `image`.")]
    pub region: Option<String> = None,
    #[schemars(description = "An image slug or numeric ID in the region.")]
    pub image: Option<String> = None,
    #[schemars(description = "VPC UUID. Omit to use the regional default VPC.")]
    pub vpc: Option<String> = None,
    #[schemars(description = "An existing subnet UUID. Omit when a declared subnet assigns this machine.")]
    pub subnet: Option<String> = None,
    pub ipv6: bool = false,
    #[schemars(description = "Credential variable prefix for DigitalOcean.")]
    pub credential: Option<VariableName> = None,
}

impl Droplet {
    pub(crate) fn offering(&self) -> Offering<'_> {
        Offering {
            scope: ProviderScope { credential: self.credential.as_ref(), location: ProviderLocation::Digitalocean { region: self.region.as_deref() } },
            launches: self.image.is_some(),
            lacks: self.region.is_none().then_some("a DigitalOcean region"),
            login: Login::Unprivileged,
            options: &[AssetOption::Ipv6],
            ..
        }
    }
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "digitalocean.Postgres", description = "DigitalOcean Managed PostgreSQL. New clusters require databases without extensions, schema files, queues or streams.")]
pub struct Postgres {
    #[schemars(description = "The DigitalOcean region slug.")]
    pub region: String,
    #[schemars(description = "The database plan size slug.")]
    pub size: String,
    pub credential: Option<VariableName> = None,
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "digitalocean.Zone")]
pub struct Zone {}
