use crate::machine::{AssetOption, Login, Offering, ProviderLocation, ProviderScope};
use crate::names::VariableName;
use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(PartialOrd, Ord)]
#[schemars(rename = "azure.VirtualMachine", description = "An Azure virtual machine in a subscription and location. Without `image`, the plan prices the offering and creates nothing.")]
pub struct VirtualMachine {
    #[schemars(description = "The Azure subscription ID.")]
    pub subscription: String,
    #[schemars(description = "The Azure location name.")]
    pub region: String,
    #[schemars(description = "The virtual machine SKU name.")]
    pub size: String,
    #[schemars(description = "A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings.")]
    pub zone: Option<String> = None,
    #[schemars(description = "Resource group for the machine and the objects created with it. Required with `image`.")]
    pub resource_group: Option<String> = None,
    pub image: Option<Image> = None,
    #[schemars(description = "The ARM resource ID of an existing network interface. Omit it to create one in the machine's network.")]
    pub network_interface: Option<String> = None,
    #[schemars(description = "Credential variable prefix for Azure.")]
    pub credential: Option<VariableName> = None,
}

impl VirtualMachine {
    pub(crate) fn offering(&self) -> Offering<'_> {
        Offering {
            scope: ProviderScope { credential: self.credential.as_ref(), location: ProviderLocation::Azure { subscription: &self.subscription, region: &self.region, zone: self.zone.as_deref() } },
            launches: self.image.is_some(),
            lacks: self.resource_group.is_none().then_some("an Azure resource group"),
            login: Login::Unprivileged,
            options: &[AssetOption::ResourceGroup, AssetOption::Lun, AssetOption::Interface, AssetOption::Ipv6],
            ..
        }
    }
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "azure.Image", description = "An Azure image resource ID or a version of a platform image.")]
pub enum Image {
    Id(String),
    Marketplace { publisher: String, offer: String, sku: String, version: String },
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "azure.FlexibleServer", description = "Azure Database for PostgreSQL Flexible Server. Provisioning is unavailable.")]
pub struct FlexibleServer {
    #[schemars(description = "The Azure subscription ID.")]
    pub subscription: String,
    #[schemars(description = "The Azure location name.")]
    pub region: String,
    #[schemars(description = "The Flexible Server SKU tier.")]
    pub tier: String,
    #[schemars(description = "The Flexible Server SKU name.")]
    pub size: String,
    pub credential: Option<VariableName> = None,
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "azure.Zone")]
pub struct Zone {
    pub subscription: String,
    pub resource_group: String,
}

#[record]
#[schemars(rename = "azure.Blob", description = "Existing Azure Blob Storage container. A token stated in `AZURE_ACCESS_TOKEN` must be issued for `https://storage.azure.com`.")]
pub struct Blob {
    #[schemars(description = "Storage account name.")]
    pub account: String,
    pub container: String,
    #[schemars(description = "Credential variable prefix for Azure.")]
    pub credential: Option<VariableName> = None,
}
