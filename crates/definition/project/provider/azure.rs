use core::num::NonZero;

use crate::names::VariableName;
use crate::provider::{Admission, AssetOption, Login, Offering, ProviderLocation, ProviderName, ProviderScope};
use crate::quantities::Size;
use crate::reference::Origin;
use crate::schema::{record, words};

// --- [TYPES] ---------------------------------------------------------------------------

#[record(PartialOrd, Ord)]
#[schemars(rename = "azure.VirtualMachine", description = "An Azure virtual machine in a subscription and location. Without `launch`, the plan prices the offering and creates nothing.")]
pub struct VirtualMachine {
    #[schemars(description = "The Azure subscription ID.")]
    pub subscription: ProviderName,
    #[schemars(description = "The Azure location name.")]
    pub region: ProviderName,
    #[schemars(description = "The virtual machine SKU name.")]
    pub size: ProviderName,
    #[schemars(description = "A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings.")]
    pub zone: Option<ProviderName> = None,
    #[schemars(description = "Resource group for the machine and the objects created with it. Required with `launch`.")]
    pub resource_group: Option<ProviderName> = None,
    #[schemars(description = "Image and network of the virtual machine to create.")]
    pub launch: Option<Launch> = None,
    #[schemars(description = "Credential variable prefix for Azure.")]
    pub credential: Option<VariableName> = None,
}

impl VirtualMachine {
    pub(crate) fn offering(&self) -> Offering<'_> {
        Offering {
            scope: ProviderScope {
                credential: self.credential.as_ref(),
                location: ProviderLocation::Azure { subscription: &self.subscription, region: Some(&self.region), zone: self.zone.as_deref() },
                placement: self.resource_group.as_deref(),
            },
            launches: self.launch.is_some(),
            lacks: self.resource_group.is_none().then_some("an Azure resource group"),
            login: Login::Unprivileged,
            unattached: self.launch.as_ref().is_some_and(|launch| launch.network_interface.is_none()),
            options: &[AssetOption::ResourceGroup, AssetOption::DiskKind, AssetOption::Lun, AssetOption::Interface, AssetOption::Ipv6],
            ..
        }
    }
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "azure.Launch", description = "Image and network of a virtual machine to create.")]
pub struct Launch {
    pub image: Image,
    #[schemars(description = "The ARM resource ID of an existing network interface. Omit when a declared subnet assigns this machine.")]
    pub network_interface: Option<ProviderName> = None,
    #[schemars(description = "Security type. Omit to let Azure choose Trusted Launch where image and size allow it.")]
    pub security: Option<Security> = None,
}

#[words]
#[schemars(rename = "azure.Security", description = "`trusted-launch` starts with Secure Boot and a virtual TPM. `standard` has neither, for unsigned drivers and for machine images.")]
pub enum Security {
    Standard,
    TrustedLaunch,
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "azure.Image", description = "An Azure image resource ID or a version of a platform image.")]
pub enum Image {
    Id(ProviderName),
    Marketplace { publisher: ProviderName, offer: ProviderName, sku: ProviderName, version: ProviderName },
}

#[record(PartialOrd, Ord)]
#[schemars(
    rename = "azure.FlexibleServer",
    description = "Azure Database for PostgreSQL Flexible Server. Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files."
)]
pub struct FlexibleServer {
    #[schemars(description = "The Azure subscription ID.")]
    pub subscription: ProviderName,
    #[schemars(description = "The Azure location name.")]
    pub region: ProviderName,
    #[schemars(description = "Resource group of the server.")]
    pub resource_group: ProviderName,
    #[schemars(description = "The Flexible Server SKU tier.")]
    pub tier: ProviderName,
    #[schemars(description = "The Flexible Server SKU name.")]
    pub size: ProviderName,
    #[schemars(description = "Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub admits: Vec<Admission> = Vec::new(),
    pub credential: Option<VariableName> = None,
}

#[record]
#[schemars(rename = "azure.Files", description = "Azure Files share with NFS in a subscription and location.")]
pub struct Files {
    #[schemars(description = "The Azure subscription ID.")]
    pub subscription: ProviderName,
    #[schemars(description = "The Azure location name.")]
    pub region: ProviderName,
    #[schemars(description = "Resource group of the share.")]
    pub resource_group: ProviderName,
    #[schemars(description = "Capacity. Required for a new share. A larger size grows it.")]
    pub size: Option<Size> = None,
    #[schemars(description = "Where Azure keeps copies of the files. Defaults to `zone`.")]
    pub redundancy: Redundancy = Redundancy::Zone,
    #[schemars(description = "Provisioned IOPS. Omit to use what Azure recommends for the size.")]
    pub iops: Option<NonZero<u32>> = None,
    #[schemars(description = "Provisioned throughput in MiB per second. Omit to use what Azure recommends for the size.")]
    pub throughput: Option<NonZero<u32>> = None,
    #[schemars(description = "The ARM resource ID of an existing subnet for the private endpoint of the share. Leave it out when a declared subnet lists the machines that mount it.")]
    pub subnet: Option<ProviderName> = None,
    #[schemars(description = "Credential variable prefix for Azure.")]
    pub credential: Option<VariableName> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
}

impl Files {
    pub(crate) fn scope(&self) -> ProviderScope<'_> {
        ProviderScope {
            credential: self.credential.as_ref(),
            location: ProviderLocation::Azure { subscription: &self.subscription, region: Some(&self.region), zone: None },
            placement: Some(&self.resource_group),
        }
    }
}

#[words]
#[schemars(rename = "azure.Redundancy", description = "Copies of an Azure share within its region.")]
pub enum Redundancy {
    #[schemars(description = "Keep copies in several availability zones.")]
    Zone,
    #[schemars(description = "Keep copies in one datacenter.")]
    Local,
}

#[record(PartialOrd, Ord)]
#[schemars(rename = "azure.Zone")]
pub struct Zone {
    pub subscription: ProviderName,
    pub resource_group: ProviderName,
}

#[record]
#[schemars(rename = "azure.Blob", description = "Existing Azure Blob Storage container. A token stated in `AZURE_ACCESS_TOKEN` must be issued for `https://storage.azure.com`.")]
pub struct Blob {
    #[schemars(description = "Storage account name.")]
    pub account: ProviderName,
    pub container: ProviderName,
    #[schemars(description = "Credential variable prefix for Azure.")]
    pub credential: Option<VariableName> = None,
}
