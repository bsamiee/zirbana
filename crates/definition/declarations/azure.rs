// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

use crate::declaration::Body;

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::types! {
    /// An Azure image resource ID or a version of a platform image.
    Image;
    ImageMarketplaceFields from serde_json::Value;
    /// Image and network of a virtual machine to create.
    Launch from serde_json::Value;
    VirtualMachine by virtual_machine;
    Files by files;
    FlexibleServer by flexible_server;
    VirtualNetwork by virtual_network;
    KeyVault by key_vault;
    Blob by blob;
    Dns by dns;
}

crate::declaration::words! {
    /// Copies of an Azure share within its region.
    Redundancy {
        /// Keep copies in several availability zones.
        Zone = "zone",
        /// Keep copies in one datacenter.
        Local = "local",
    }
    /// `trusted-launch` starts with Secure Boot and a virtual TPM. `standard` has neither, for unsigned drivers and for machine images.
    Security {
        Standard = "standard",
        TrustedLaunch = "trusted-launch",
    }
}

impl Image {
    pub fn id(id: impl Into<String>) -> Self { Self(Body::default().with("id", id)) }
    pub fn marketplace(marketplace: impl Into<ImageMarketplaceFields>) -> Self { Self(Body::default().with("marketplace", marketplace)) }
}

impl ImageMarketplaceFields {
    pub fn new(publisher: impl Into<String>, offer: impl Into<String>, sku: impl Into<String>, version: impl Into<String>) -> Self { Self(Body::default().with("publisher", publisher).with("offer", offer).with("sku", sku).with("version", version)) }
}

impl Launch {
    pub fn new(image: impl Into<Image>) -> Self { Self(Body::default().with("image", image)) }
    /// The ARM resource ID of an existing network interface. Omit when a declared subnet assigns this machine.
    pub fn network_interface(self, network_interface: impl Into<String>) -> Self { Self(self.0.with("networkInterface", network_interface)) }
    /// Security type. Omit to let Azure choose Trusted Launch where image and size allow it.
    pub fn security(self, security: impl Into<Security>) -> Self { Self(self.0.with("security", security)) }
}

impl VirtualMachine {
    /// Credential variable prefix for Azure.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// Image and network of the virtual machine to create.
    pub fn launch(self, launch: impl Into<Launch>) -> Self { Self(self.0.with("launch", launch)) }
    /// Resource group for the machine and the objects created with it. Required with `launch`.
    pub fn resource_group(self, resource_group: impl Into<String>) -> Self { Self(self.0.with("resourceGroup", resource_group)) }
    /// A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings.
    pub fn zone(self, zone: impl Into<String>) -> Self { Self(self.0.with("zone", zone)) }
}

impl Files {
    crate::origin! {}
    /// Credential variable prefix for Azure.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// Provisioned IOPS. Omit to use what Azure recommends for the size.
    pub fn iops(self, iops: impl Into<i64>) -> Self { Self(self.0.with("iops", iops)) }
    /// Where Azure keeps copies of the files. Defaults to `zone`.
    pub fn redundancy(self, redundancy: impl Into<Redundancy>) -> Self { Self(self.0.with("redundancy", redundancy)) }
    /// Capacity. Required for a new share. A larger size grows it.
    pub fn size(self, size: impl Into<String>) -> Self { Self(self.0.with("size", size)) }
    /// The ARM resource ID of an existing subnet for the private endpoint of the share. Leave it out when a declared subnet lists the machines that mount it.
    pub fn subnet(self, subnet: impl Into<String>) -> Self { Self(self.0.with("subnet", subnet)) }
    /// Provisioned throughput in MiB per second. Omit to use what Azure recommends for the size.
    pub fn throughput(self, throughput: impl Into<i64>) -> Self { Self(self.0.with("throughput", throughput)) }
}

impl FlexibleServer {
    /// Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.
    pub fn admits<Form>(self, admits: impl crate::Elements<crate::Admission, Form>) -> Self { Self(self.0.with_items("admits", admits)) }
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

impl VirtualNetwork {
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

impl KeyVault {
    /// Credential variable prefix. Omit to allow the machine's Azure identity.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// Version identifier. Omit to read the current version.
    pub fn version(self, version: impl Into<String>) -> Self { Self(self.0.with("version", version)) }
}

impl Blob {
    /// Credential variable prefix for Azure.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

impl Dns {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    crate::origin! {}
    crate::resource_options! {}
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// An Azure virtual machine in a subscription and location.
///
/// Without `launch`, the plan prices the offering and creates nothing.
///
/// - `subscription`: The Azure subscription ID.
/// - `region`: The Azure location name.
/// - `size`: The virtual machine SKU name.
#[track_caller]
pub fn virtual_machine(subscription: impl Into<String>, region: impl Into<String>, size: impl Into<String>) -> VirtualMachine { VirtualMachine(Body::declared("virtual_machine", Some("azure.virtualMachine"), None).with("subscription", subscription).with("region", region).with("size", size)) }

/// Azure Files share with NFS in a subscription and location.
///
/// - `subscription`: The Azure subscription ID.
/// - `region`: The Azure location name.
/// - `resource_group`: Resource group of the share.
#[track_caller]
pub fn files(subscription: impl Into<String>, region: impl Into<String>, resource_group: impl Into<String>) -> Files { Files(Body::declared("files", Some("azure.files"), None).with("subscription", subscription).with("region", region).with("resourceGroup", resource_group)) }

/// Azure Database for PostgreSQL Flexible Server.
///
/// Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files.
///
/// - `subscription`: The Azure subscription ID.
/// - `region`: The Azure location name.
/// - `resource_group`: Resource group of the server.
/// - `tier`: The Flexible Server SKU tier.
/// - `size`: The Flexible Server SKU name.
#[track_caller]
pub fn flexible_server(subscription: impl Into<String>, region: impl Into<String>, resource_group: impl Into<String>, tier: impl Into<String>, size: impl Into<String>) -> FlexibleServer { FlexibleServer(Body::declared("flexible_server", Some("azure.flexibleServer"), None).with("subscription", subscription).with("region", region).with("resourceGroup", resource_group).with("tier", tier).with("size", size)) }

/// Azure virtual network in one region of a resource group.
#[track_caller]
pub fn virtual_network(subscription: impl Into<String>, resource_group: impl Into<String>, region: impl Into<String>) -> VirtualNetwork { VirtualNetwork(Body::declared("virtual_network", Some("azure.virtualNetwork"), None).with("subscription", subscription).with("resourceGroup", resource_group).with("region", region)) }

/// An Azure Key Vault secret holding a JSON object of string values.
#[track_caller]
pub fn key_vault(vault: impl Into<String>, secret: impl Into<String>) -> KeyVault { KeyVault(Body::declared("key_vault", Some("azure.keyVault"), None).with("vault", vault).with("secret", secret)) }

/// Existing Azure Blob Storage container.
///
/// - `account`: Storage account name.
#[track_caller]
pub fn blob(account: impl Into<String>, container: impl Into<String>) -> Blob { Blob(Body::declared("blob", Some("azure.blob"), None).with("account", account).with("container", container)) }

/// A public Azure DNS zone in its subscription and resource group.
///
/// - `domain`: Domain of the zone. The document writes it as `zone:<domain>`.
#[track_caller]
pub fn dns(domain: impl Into<String>, subscription: impl Into<String>, resource_group: impl Into<String>) -> Dns { Dns(Body::declared("dns", Some("azure.dns"), None).with_address("zone", domain).with("subscription", subscription).with("resourceGroup", resource_group)) }
