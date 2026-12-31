use core::num::NonZero;

use crate::names::{VariableName, text};
use crate::provider::{Admission, AssetOption, Login, Offering, ProviderLocation, ProviderName, ProviderScope};
use crate::quantities::Size;
use crate::reference::Origin;
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

text! {
    BillingExport(
        named "a BigQuery table as `project.dataset.table`, such as `shop.billing.gcp_billing_export_resource_v1_0A1B2C_3D4E5F_6A7B8C`",
        r"(?:[a-z0-9.-]+:)?[a-z][a-z0-9-]*\.[A-Za-z0-9_]+\.[A-Za-z0-9_-]+"
    );
}

crate::Rewrite! { BillingExport }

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
            scope: ProviderScope { credential: self.credential.as_ref(), location: ProviderLocation::Google { project: &self.project, region: None, zone: Some(&self.zone) }, .. },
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
    description = "Cloud SQL for PostgreSQL in a Google Cloud project and region. Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files."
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

#[record]
#[schemars(rename = "google.Filestore", description = "Filestore instance in a Google Cloud project.")]
pub struct Filestore {
    #[schemars(description = "The Google Cloud project ID.")]
    pub project: ProviderName,
    #[schemars(description = "Region or zone that keeps the files.")]
    pub location: Location,
    #[schemars(description = "Capacity. Required for a new instance. A larger size grows it.")]
    pub size: Option<Size> = None,
    #[schemars(description = "Service tier as Google names it, such as `ENTERPRISE`. Omit for the regional tier in a region and the zonal one in a zone.")]
    pub tier: Option<ProviderName> = None,
    #[schemars(description = "Provisioned IOPS, for a tier and size that take them. Omit to let the size decide.")]
    pub iops: Option<NonZero<u32>> = None,
    #[schemars(description = "An existing network resource path to mount the instance from. Leave it out when a declared network holds the machines that mount it.")]
    pub network: Option<ProviderName> = None,
    #[schemars(description = "Name of an allocated address range for private services access. Omit to peer the instance with the network directly.")]
    pub reserved_range: Option<ProviderName> = None,
    #[schemars(description = "Credential variable prefix for Google Cloud.")]
    pub credential: Option<VariableName> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
}

impl Filestore {
    pub(crate) fn scope(&self) -> ProviderScope<'_> {
        let region = self.location.try_as_region_ref().map(|region| &**region);
        ProviderScope { credential: self.credential.as_ref(), location: ProviderLocation::Google { project: &self.project, region, zone: self.location.try_as_zone_ref().map(|zone| &**zone) }, .. }
    }
}

#[record(strum::EnumTryAs)]
#[schemars(rename = "google.Location", description = "Region or zone that keeps the files of a Filestore instance.")]
pub enum Location {
    #[schemars(description = "Keep the files in several zones of a region, such as `europe-west3`.")]
    Region(ProviderName),
    #[schemars(description = "Keep the files in one zone, such as `europe-west3-a`.")]
    Zone(ProviderName),
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "google.Zone")]
pub struct Zone {
    pub project: ProviderName,
}
