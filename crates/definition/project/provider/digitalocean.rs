#![expect(clippy::empty_enums, reason = "Serde derives an enum of its fields for a record that takes no option")]

use crate::names::VariableName;
use crate::provider::{Admission, AssetOption, Login, Offering, ProviderLocation, ProviderName, ProviderScope};
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(PartialOrd, Ord)]
#[schemars(rename = "digitalocean.Droplet", description = "A Droplet size and region. Without `launch`, the plan prices the offering and creates nothing.")]
pub struct Droplet {
    #[schemars(description = "The size slug of the Droplet.")]
    pub size: ProviderName,
    #[schemars(description = "A region slug. Omit it to discover the size in every offered region. Required with `launch`.")]
    pub region: Option<ProviderName> = None,
    #[schemars(description = "Image and network of the Droplet to create.")]
    pub launch: Option<Launch> = None,
    #[schemars(description = "Credential variable prefix for DigitalOcean.")]
    pub credential: Option<VariableName> = None,
}

impl Droplet {
    pub(crate) fn offering(&self) -> Offering<'_> {
        Offering {
            scope: ProviderScope { credential: self.credential.as_ref(), location: ProviderLocation::Digitalocean { region: self.region.as_deref() }, .. },
            launches: self.launch.is_some(),
            lacks: self.region.is_none().then_some("a DigitalOcean region"),
            login: Login::Unprivileged,
            subnet: self.launch.as_ref().and_then(|launch| launch.subnet.as_deref()),
            options: &[AssetOption::Ipv6],
            ..
        }
    }
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "digitalocean.Launch", description = "Image and network of a Droplet to create.")]
pub struct Launch {
    #[schemars(description = "An image slug or numeric ID in the region.")]
    pub image: ProviderName,
    #[schemars(description = "VPC UUID. Omit to use the regional default VPC.")]
    pub vpc: Option<ProviderName> = None,
    #[schemars(description = "UUID of an existing subnet of `vpc`. Leave it out when a declared subnet lists this machine.")]
    pub subnet: Option<ProviderName> = None,
    pub ipv6: bool = false,
}

#[record(PartialOrd, Ord)]
#[schemars(
    rename = "digitalocean.Postgres",
    description = "DigitalOcean Managed PostgreSQL. Clusters take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files."
)]
pub struct Postgres {
    #[schemars(description = "The DigitalOcean region slug.")]
    pub region: ProviderName,
    #[schemars(description = "The database plan size slug.")]
    pub size: ProviderName,
    #[schemars(description = "Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub admits: Vec<Admission> = Vec::new(),
    pub credential: Option<VariableName> = None,
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "digitalocean.Zone")]
pub struct Zone {}
