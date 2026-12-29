// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::choice! {
    /// An Azure image resource ID or a version of a platform image.
    Image {

    }
}

impl Image {
    pub fn id(id: impl Into<String>) -> Self { Self(crate::declaration::Content::record().with("id", crate::declaration::Content::text(id))) }

    pub fn marketplace(marketplace: impl Into<ImageMarketplaceMarketplace>) -> Self { Self(crate::declaration::Content::record().with("marketplace", ImageMarketplaceMarketplace::into_content(marketplace.into()))) }
}

crate::declaration::record! {
    ImageMarketplaceMarketplace;
}

impl ImageMarketplaceMarketplace {
    pub fn offer(self, offer: impl Into<String>) -> Self { Self(self.0.with("offer", crate::declaration::Content::text(offer))) }

    pub fn publisher(self, publisher: impl Into<String>) -> Self { Self(self.0.with("publisher", crate::declaration::Content::text(publisher))) }

    pub fn sku(self, sku: impl Into<String>) -> Self { Self(self.0.with("sku", crate::declaration::Content::text(sku))) }

    pub fn version(self, version: impl Into<String>) -> Self { Self(self.0.with("version", crate::declaration::Content::text(version))) }
}

crate::declaration::record! {
    /// Image and network of a virtual machine to create.
    Launch;
}

impl Launch {
    pub fn image(self, image: impl Into<Image>) -> Self { Self(self.0.with("image", Image::into_content(image.into()))) }

    /// The ARM resource ID of an existing network interface. Omit when a declared subnet assigns this machine.
    pub fn network_interface(self, network_interface: impl Into<String>) -> Self { Self(self.0.with("networkInterface", crate::declaration::Content::text(network_interface))) }

    /// Security type. Omit to let Azure choose Trusted Launch where image and size allow it.
    pub fn security(self, security: Security) -> Self { Self(self.0.with("security", security.into_content())) }
}

crate::declaration::words! {
    /// `trusted-launch` starts with Secure Boot and a virtual TPM. `standard` has neither, for unsigned drivers and for machine images.
    Security {
        Standard = "standard",
        TrustedLaunch = "trusted-launch",
    }
}

crate::declaration::handle! {
    /// An Azure virtual machine in a subscription and location. Without `launch`, the plan prices the offering and creates nothing.
    VirtualMachine = crate::declaration::Kind { builder: "virtualMachine", tag: Some("azure.virtualMachine"), identity: None, shared: None, segment: None, child: None };
}

impl VirtualMachine {
    /// Credential variable prefix for Azure.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// Image and network of the virtual machine to create.
    pub fn launch(self, launch: impl Into<Launch>) -> Self { Self(self.0.with("launch", Launch::into_content(launch.into()))) }

    /// The Azure location name.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", crate::declaration::Content::text(region))) }

    /// Resource group for the machine and the objects created with it. Required with `launch`.
    pub fn resource_group(self, resource_group: impl Into<String>) -> Self { Self(self.0.with("resourceGroup", crate::declaration::Content::text(resource_group))) }

    /// The virtual machine SKU name.
    pub fn size(self, size: impl Into<String>) -> Self { Self(self.0.with("size", crate::declaration::Content::text(size))) }

    /// The Azure subscription ID.
    pub fn subscription(self, subscription: impl Into<String>) -> Self { Self(self.0.with("subscription", crate::declaration::Content::text(subscription))) }

    /// A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings.
    pub fn zone(self, zone: impl Into<String>) -> Self { Self(self.0.with("zone", crate::declaration::Content::text(zone))) }
}

crate::declaration::handle! {
    /// Azure Database for PostgreSQL Flexible Server. New servers require databases without extensions, schema files, queues or streams.
    FlexibleServer = crate::declaration::Kind { builder: "flexibleServer", tag: Some("azure.flexibleServer"), identity: None, shared: None, segment: None, child: None };
}

impl FlexibleServer {
    /// Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.
    pub fn admits(self, admits: impl IntoIterator<Item = impl Into<crate::Admission>>) -> Self { Self(self.0.extended("admits", admits.into_iter().map(|item| crate::Admission::into_content(item.into())))) }

    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// The Azure location name.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", crate::declaration::Content::text(region))) }

    /// Resource group of the server.
    pub fn resource_group(self, resource_group: impl Into<String>) -> Self { Self(self.0.with("resourceGroup", crate::declaration::Content::text(resource_group))) }

    /// The Flexible Server SKU name.
    pub fn size(self, size: impl Into<String>) -> Self { Self(self.0.with("size", crate::declaration::Content::text(size))) }

    /// The Azure subscription ID.
    pub fn subscription(self, subscription: impl Into<String>) -> Self { Self(self.0.with("subscription", crate::declaration::Content::text(subscription))) }

    /// The Flexible Server SKU tier.
    pub fn tier(self, tier: impl Into<String>) -> Self { Self(self.0.with("tier", crate::declaration::Content::text(tier))) }
}

crate::declaration::handle! {
    /// Azure virtual network in one region of a resource group.
    VirtualNetwork = crate::declaration::Kind { builder: "virtualNetwork", tag: Some("azure.virtualNetwork"), identity: None, shared: None, segment: None, child: None };
}

impl VirtualNetwork {
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }
}

crate::declaration::handle! {
    /// An Azure Key Vault secret holding a JSON object of string values.
    KeyVault = crate::declaration::Kind { builder: "keyVault", tag: Some("azure.keyVault"), identity: None, shared: None, segment: None, child: None };
}

impl KeyVault {
    /// Credential variable prefix. Omit to allow the machine's Azure identity.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// Version identifier. Omit to read the current version.
    pub fn version(self, version: impl Into<String>) -> Self { Self(self.0.with("version", crate::declaration::Content::text(version))) }
}

crate::declaration::handle! {
    /// Existing Azure Blob Storage container.
    Blob = crate::declaration::Kind { builder: "blob", tag: Some("azure.blob"), identity: None, shared: None, segment: None, child: None };
}

impl Blob {
    /// Credential variable prefix for Azure.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }
}

crate::declaration::handle! {
    /// A public Azure DNS zone in its subscription and resource group.
    Dns = crate::declaration::Kind { builder: "dns", tag: Some("azure.dns"), identity: Some("id"), shared: None, segment: None, child: None };
}

impl Dns {
    /// Native ID of an existing object to take over. The engine then manages it as one it created.
    pub fn adopt(self, adopt: impl Into<String>) -> Self { Self(self.0.with("adopt", crate::declaration::Content::text(adopt))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| crate::declaration::Content::text(item)))) }

    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// Native ID of an object to read. The engine uses it and never changes or removes it.
    pub fn existing(self, existing: impl Into<String>) -> Self { Self(self.0.with("existing", crate::declaration::Content::text(existing))) }

    /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
    pub fn mark(self, mark: impl Into<String>) -> Self { Self(self.0.with("mark", crate::declaration::Content::text(mark))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", crate::declaration::Content::flag(protect))) }

    pub fn resource_group(self, resource_group: impl Into<String>) -> Self { Self(self.0.with("resourceGroup", crate::declaration::Content::text(resource_group))) }

    pub fn subscription(self, subscription: impl Into<String>) -> Self { Self(self.0.with("subscription", crate::declaration::Content::text(subscription))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// An Azure virtual machine in a subscription and location. Without `launch`, the plan prices the offering and creates nothing.
#[track_caller]
pub fn virtual_machine() -> VirtualMachine { VirtualMachine(crate::declaration::Declaration::new(&VirtualMachine::KIND)) }

/// Azure Database for PostgreSQL Flexible Server. New servers require databases without extensions, schema files, queues or streams.
#[track_caller]
pub fn flexible_server() -> FlexibleServer { FlexibleServer(crate::declaration::Declaration::new(&FlexibleServer::KIND)) }

/// Azure virtual network in one region of a resource group.
#[track_caller]
pub fn virtual_network(subscription: impl Into<String>, resource_group: impl Into<String>, region: impl Into<String>) -> VirtualNetwork { VirtualNetwork(crate::declaration::Declaration::new(&VirtualNetwork::KIND).with("subscription", crate::declaration::Content::text(subscription)).with("resourceGroup", crate::declaration::Content::text(resource_group)).with("region", crate::declaration::Content::text(region))) }

/// An Azure Key Vault secret holding a JSON object of string values.
#[track_caller]
pub fn key_vault(vault: impl Into<String>, secret: impl Into<String>) -> KeyVault { KeyVault(crate::declaration::Declaration::new(&KeyVault::KIND).with("vault", crate::declaration::Content::text(vault)).with("secret", crate::declaration::Content::text(secret))) }

/// Existing Azure Blob Storage container.
#[track_caller]
pub fn blob(account: impl Into<String>, container: impl Into<String>) -> Blob { Blob(crate::declaration::Declaration::new(&Blob::KIND).with("account", crate::declaration::Content::text(account)).with("container", crate::declaration::Content::text(container))) }

/// A public Azure DNS zone in its subscription and resource group.
#[track_caller]
pub fn dns(domain: impl Into<String>) -> Dns { Dns(crate::declaration::Declaration::new(&Dns::KIND).with("id", crate::declaration::Content::address("zone", domain))) }
