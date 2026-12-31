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
    ) -> Zone at stated {
        kind { tag: "digitalocean.zone" }
        options {
            ..origin;
            ..resource_options;
            credential: String;
        }
    }
}
