use crate::machine::{AssetOption, Login, Offering, ProviderLocation, ProviderScope};
use crate::names::VariableName;
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(PartialOrd, Ord)]
#[schemars(rename = "google.Compute", description = "A Compute Engine instance in a Google Cloud project and zone. Without `image`, the plan prices the offering and creates nothing.")]
pub struct Compute {
    #[schemars(description = "The Google Cloud project ID.")]
    pub project: String,
    #[schemars(description = "The Compute Engine zone.")]
    pub zone: String,
    #[schemars(description = "The Compute Engine machine type name.")]
    pub machine_type: String,
    #[schemars(description = "The source image resource path for the boot disk.")]
    pub image: Option<String> = None,
    #[schemars(description = "An existing network resource path. Omit when a subnetwork identifies its network.")]
    pub network: Option<String> = None,
    pub subnetwork: Option<String> = None,
    pub external_ip: bool = false,
    #[schemars(description = "Credential variable prefix for Google Cloud.")]
    pub credential: Option<VariableName> = None,
}

impl Compute {
    pub(crate) fn offering(&self) -> Offering<'_> {
        Offering {
            scope: ProviderScope { credential: self.credential.as_ref(), location: ProviderLocation::Google { project: &self.project, zone: &self.zone } },
            launches: self.image.is_some(),
            login: Login::Unprivileged,
            unattached: self.network.is_none() && self.subnetwork.is_none(),
            private: !self.external_ip,
            options: &[AssetOption::Device, AssetOption::Interface],
            ..
        }
    }
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "google.CloudSql", description = "Cloud SQL for PostgreSQL in a Google Cloud project and region. Provisioning is unavailable.")]
pub struct CloudSql {
    #[schemars(description = "The Google Cloud project ID.")]
    pub project: String,
    #[schemars(description = "The Google Cloud region.")]
    pub region: String,
    #[schemars(description = "The Cloud SQL instance tier.")]
    pub tier: String,
    pub credential: Option<VariableName> = None,
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "google.Zone")]
pub struct Zone {
    pub project: String,
}
