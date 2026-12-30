// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::record! {
    /// Image and network of a Compute Engine instance to create.
    Launch(
        /// The source image resource path for the boot disk.
        image: String,
    ) {
        /// Assign a public IPv4 address.
        external_ip = "externalIp": bool;
        /// An existing network resource path. Omit when a subnetwork identifies its network.
        network: String;
        /// An existing subnetwork resource path. Leave it out when a declared subnet lists this machine.
        subnetwork: String;
    }
}

crate::declaration::choice! {
    /// Region or zone that keeps the files of a Filestore instance.
    Location {
        /// Keep the files in several zones of a region, such as `europe-west3`.
        fn region(region: String);
        /// Keep the files in one zone, such as `europe-west3-a`.
        fn zone(zone: String);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

crate::declaration::handle! {
    /// A Compute Engine instance in a Google Cloud project and zone. Without `launch`, the plan prices the offering and creates nothing.
    pub fn compute(
        /// The Google Cloud project ID.
        project: String,
        /// The Compute Engine zone.
        zone: String,
        /// The Compute Engine machine type name.
        machine_type = "machineType": String,
    ) -> Compute {
        kind { tag: "google.compute" }
        options {
            /// Credential variable prefix for Google Cloud.
            credential: String;
            /// Image and network of the instance to create.
            launch: Launch;
        }
    }
}

crate::declaration::handle! {
    /// Filestore instance in a Google Cloud project.
    pub fn filestore(
        /// The Google Cloud project ID.
        project: String,
        /// Region or zone that keeps the files.
        location: Location,
    ) -> Filestore {
        kind { tag: "google.filestore" }
        options {
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Credential variable prefix for Google Cloud.
            credential: String;
            /// Native ID of an object to read. The engine uses it and never changes or removes it.
            existing: String;
            /// Provisioned IOPS, for a tier and size that take them. Omit to let the size decide.
            iops: i64;
            /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
            mark: String;
            /// An existing network resource path to mount the instance from. Leave it out when a declared network holds the machines that mount it.
            network: String;
            /// Name of an allocated address range for private services access. Omit to peer the instance with the network directly.
            reserved_range = "reservedRange": String;
            /// Capacity. Required for a new instance. A larger size grows it.
            size: String;
            /// Service tier as Google names it, such as `ENTERPRISE`. Omit for the regional tier in a region and the zonal one in a zone.
            tier: String;
        }
    }
}

crate::declaration::handle! {
    /// Cloud SQL for PostgreSQL in a Google Cloud project and region. Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files.
    pub fn cloud_sql(
        /// The Google Cloud project ID.
        project: String,
        /// The Google Cloud region.
        region: String,
        /// The Cloud SQL instance tier.
        tier: String,
    ) -> CloudSql {
        kind { tag: "google.cloudSql" }
        options {
            /// Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.
            admits: [crate::Admission];
            credential: String;
        }
    }
}

crate::declaration::handle! {
    /// Google Cloud VPC network of a project. Each of its subnets states a region.
    pub fn vpc(project: String) -> Vpc {
        kind { tag: "google.vpc" }
        options {
            credential: String;
        }
    }
}

crate::declaration::handle! {
    /// A Google Secret Manager version holding a JSON object of string values.
    pub fn secret_manager(
        /// Full secret resource name, such as projects/my-project/secrets/application.
        secret: String,
    ) -> SecretManager {
        kind { tag: "google.secretManager" }
        options {
            /// Credential variable prefix. Omit to allow Google Application Default Credentials.
            credential: String;
            /// API endpoint for a regional secret. Omit to use the global endpoint.
            endpoint: String;
            /// Version number or alias. Omit to read latest.
            version: String;
        }
    }
}

crate::declaration::handle! {
    /// Existing Google Cloud Storage bucket.
    pub fn storage(
        /// Provider-assigned bucket name.
        bucket: String,
    ) -> Storage {
        kind { tag: "google.storage" }
        options {
            /// Credential variable prefix for the bucket's account.
            credential: String;
        }
    }
}

crate::declaration::handle! {
    /// Cloud DNS public managed zone in its Google Cloud project. State its name or ID as `existing` or `adopt` when the project holds several zones of the domain.
    pub fn dns(
        /// Domain of the zone. The document writes it as `zone:<domain>`.
        domain = "id": String => address("zone"),
        project: String,
    ) -> Dns {
        kind { tag: "google.dns" }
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
