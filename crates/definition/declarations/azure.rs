// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::choice! {
    /// An Azure image resource ID or a version of a platform image.
    Image {
        fn id(id: String);
        fn marketplace(marketplace: ImageMarketplaceFields);
    }
}

crate::declaration::record! {
    ImageMarketplaceFields(publisher: String, offer: String, sku: String, version: String) {}
}

crate::declaration::record! {
    /// Image and network of a virtual machine to create.
    Launch(image: Image) {
        /// The ARM resource ID of an existing network interface. Omit when a declared subnet assigns this machine.
        network_interface = "networkInterface": String;
        /// Security type. Omit to let Azure choose Trusted Launch where image and size allow it.
        security: Security;
    }
}

crate::declaration::words! {
    /// Copies of an Azure share within its region.
    Redundancy {
        /// Keep copies in several availability zones.
        Zone = "zone",
        /// Keep copies in one datacenter.
        Local = "local",
    }
}

crate::declaration::words! {
    /// `trusted-launch` starts with Secure Boot and a virtual TPM. `standard` has neither, for unsigned drivers and for machine images.
    Security {
        Standard = "standard",
        TrustedLaunch = "trusted-launch",
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

crate::declaration::handle! {
    /// An Azure virtual machine in a subscription and location. Without `launch`, the plan prices the offering and creates nothing.
    pub fn virtual_machine(
        /// The Azure subscription ID.
        subscription: String,
        /// The Azure location name.
        region: String,
        /// The virtual machine SKU name.
        size: String,
    ) -> VirtualMachine {
        kind { tag: "azure.virtualMachine" }
        options {
            /// Credential variable prefix for Azure.
            credential: String;
            /// Image and network of the virtual machine to create.
            launch: Launch;
            /// Resource group for the machine and the objects created with it. Required with `launch`.
            resource_group = "resourceGroup": String;
            /// A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings.
            zone: String;
        }
    }
}

crate::declaration::handle! {
    /// Azure Files share with NFS in a subscription and location.
    pub fn files(
        /// The Azure subscription ID.
        subscription: String,
        /// The Azure location name.
        region: String,
        /// Resource group of the share.
        resource_group = "resourceGroup": String,
    ) -> Files {
        kind { tag: "azure.files" }
        options {
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Credential variable prefix for Azure.
            credential: String;
            /// Native ID of an object to read. The engine uses it and never changes or removes it.
            existing: String;
            /// Provisioned IOPS. Omit to use what Azure recommends for the size.
            iops: i64;
            /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
            mark: String;
            /// Where Azure keeps copies of the files. Defaults to `zone`.
            redundancy: Redundancy;
            /// Capacity. Required for a new share. A larger size grows it.
            size: String;
            /// The ARM resource ID of an existing subnet for the private endpoint of the share. Leave it out when a declared subnet lists the machines that mount it.
            subnet: String;
            /// Provisioned throughput in MiB per second. Omit to use what Azure recommends for the size.
            throughput: i64;
        }
    }
}

crate::declaration::handle! {
    /// Azure Database for PostgreSQL Flexible Server. Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files.
    pub fn flexible_server(
        /// The Azure subscription ID.
        subscription: String,
        /// The Azure location name.
        region: String,
        /// Resource group of the server.
        resource_group = "resourceGroup": String,
        /// The Flexible Server SKU tier.
        tier: String,
        /// The Flexible Server SKU name.
        size: String,
    ) -> FlexibleServer {
        kind { tag: "azure.flexibleServer" }
        options {
            /// Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.
            admits: [crate::Admission];
            credential: String;
        }
    }
}

crate::declaration::handle! {
    /// Azure virtual network in one region of a resource group.
    pub fn virtual_network(subscription: String, resource_group = "resourceGroup": String, region: String) -> VirtualNetwork {
        kind { tag: "azure.virtualNetwork" }
        options {
            credential: String;
        }
    }
}

crate::declaration::handle! {
    /// An Azure Key Vault secret holding a JSON object of string values.
    pub fn key_vault(vault: String, secret: String) -> KeyVault {
        kind { tag: "azure.keyVault" }
        options {
            /// Credential variable prefix. Omit to allow the machine's Azure identity.
            credential: String;
            /// Version identifier. Omit to read the current version.
            version: String;
        }
    }
}

crate::declaration::handle! {
    /// Existing Azure Blob Storage container.
    pub fn blob(
        /// Storage account name.
        account: String,
        container: String,
    ) -> Blob {
        kind { tag: "azure.blob" }
        options {
            /// Credential variable prefix for Azure.
            credential: String;
        }
    }
}

crate::declaration::handle! {
    /// A public Azure DNS zone in its subscription and resource group.
    pub fn dns(
        /// Domain of the zone. The document writes it as `zone:<domain>`.
        domain = "id": String => address("zone"),
        subscription: String,
        resource_group = "resourceGroup": String,
    ) -> Dns {
        kind { tag: "azure.dns" }
        options {
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            credential: String;
            /// Native ID of an object to read. The engine uses it and never changes or removes it.
            existing: String;
            /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
            mark: String;
            /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
            protect: bool;
        }
    }
}
