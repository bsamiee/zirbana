// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::record! {
    /// Image and network of a Droplet to create.
    Launch(
        /// An image slug or numeric ID in the region.
        image: String,
    ) {
        ipv6: bool;
        /// UUID of an existing subnet of `vpc`. Leave it out when a declared subnet lists this machine.
        subnet: String;
        /// VPC UUID. Omit to use the regional default VPC.
        vpc: String;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

crate::declaration::handle! {
    /// A Droplet size and region. Without `launch`, the plan prices the offering and creates nothing.
    pub fn droplet(
        /// The size slug of the Droplet.
        size: String,
    ) -> Droplet {
        kind { tag: "digitalocean.droplet" }
        options {
            /// Credential variable prefix for DigitalOcean.
            credential: String;
            /// Image and network of the Droplet to create.
            launch: Launch;
            /// A region slug. Omit it to discover the size in every offered region. Required with `launch`.
            region: String;
        }
    }
}

crate::declaration::handle! {
    /// DigitalOcean Managed PostgreSQL. Clusters take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files.
    pub fn postgres(
        /// The DigitalOcean region slug.
        region: String,
        /// The database plan size slug.
        size: String,
    ) -> Postgres {
        kind { tag: "digitalocean.postgres" }
        options {
            /// Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.
            admits: [crate::Admission];
            credential: String;
        }
    }
}

crate::declaration::handle! {
    /// DigitalOcean Spaces for app object storage. Provisioning is unavailable.
    pub fn spaces(
        /// Provider region for the bucket.
        region: String,
    ) -> Spaces {
        kind { tag: "digitalocean.spaces" }
        options {
            /// Credential variable prefix for the provider account.
            credential: String;
        }
    }
}

crate::declaration::handle! {
    /// DigitalOcean VPC network in one region.
    pub fn vpc(region: String) -> Vpc {
        kind { tag: "digitalocean.vpc" }
        options {
            credential: String;
        }
    }
}

crate::declaration::handle! {
    /// DigitalOcean DNS zone in the account selected by the credentials.
    pub fn zone(
        /// Domain of the zone. The document writes it as `zone:<domain>`.
        domain = "id": String => address("zone"),
    ) -> Zone {
        kind { tag: "digitalocean.zone" }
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
