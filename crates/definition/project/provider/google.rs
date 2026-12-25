use crate::hosting::Admission;
use crate::machine::{AssetOption, Login, Offering, ProviderLocation, ProviderScope};
use crate::names::{VariableName, text};
use crate::provider::ProviderName;
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

text! {
    BillingExport(
        named "a BigQuery table as `project.dataset.table`, such as `shop.billing.gcp_billing_export_resource_v1_0A1B2C_3D4E5F_6A7B8C`",
        r"(?:[a-z0-9.-]+:)?[a-z][a-z0-9-]*\.[A-Za-z0-9_]+\.[A-Za-z0-9_-]+"
    );
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "google.Compute", description = "A Compute Engine instance in a Google Cloud project and zone. Without `launch`, the plan prices the offering and creates nothing.")]
pub struct Compute {
    #[schemars(description = "The Google Cloud project ID.")]
    pub project: ProviderName,
    #[schemars(description = "The Compute Engine zone.")]
    pub zone: ProviderName,
    #[schemars(description = "The Compute Engine machine type name.")]
    pub machine_type: ProviderName,
    #[schemars(description = "Image and network of the instance to create.")]
    pub launch: Option<Launch> = None,
    #[schemars(description = "Credential variable prefix for Google Cloud.")]
    pub credential: Option<VariableName> = None,
}

impl Compute {
    pub(crate) fn offering(&self) -> Offering<'_> {
        Offering {
            scope: ProviderScope { credential: self.credential.as_ref(), location: ProviderLocation::Google { project: &self.project, zone: Some(&self.zone) } },
            launches: self.launch.is_some(),
            login: Login::Unprivileged,
            unattached: self.launch.as_ref().is_some_and(|launch| launch.network.is_none() && launch.subnetwork.is_none()),
            subnet: self.launch.as_ref().and_then(|launch| launch.subnetwork.as_deref()),
            private: self.launch.as_ref().is_some_and(|launch| !launch.external_ip),
            options: &[AssetOption::Device, AssetOption::DiskKind, AssetOption::Interface, AssetOption::Ipv6],
            ..
        }
    }
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "google.Launch", description = "Image and network of a Compute Engine instance to create.")]
pub struct Launch {
    #[schemars(description = "The source image resource path for the boot disk.")]
    pub image: ProviderName,
    #[schemars(description = "An existing network resource path. Omit when a subnetwork identifies its network.")]
    pub network: Option<ProviderName> = None,
    #[schemars(description = "An existing subnetwork resource path. Leave it out when a declared subnet lists this machine.")]
    pub subnetwork: Option<ProviderName> = None,
    #[schemars(description = "Assign a public IPv4 address.")]
    pub external_ip: bool = false,
}

#[record(PartialOrd, Ord)]
#[schemars(
    rename = "google.CloudSql",
    description = "Cloud SQL for PostgreSQL in a Google Cloud project and region. New servers require databases without extensions, schema files, queues or streams."
)]
pub struct CloudSql {
    #[schemars(description = "The Google Cloud project ID.")]
    pub project: ProviderName,
    #[schemars(description = "The Google Cloud region.")]
    pub region: ProviderName,
    #[schemars(description = "The Cloud SQL instance tier.")]
    pub tier: ProviderName,
    #[schemars(description = "Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub admits: Vec<Admission> = Vec::new(),
    pub credential: Option<VariableName> = None,
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "google.Zone")]
pub struct Zone {
    pub project: ProviderName,
}
