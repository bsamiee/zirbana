// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

use crate::declaration::Body;

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::types! {
    /// Image and network of a Droplet to create.
    Launch from serde_json::Value;
    Droplet by droplet;
    Postgres by postgres;
    Spaces by spaces;
    Vpc by vpc;
    Zone by zone;
}

impl Launch {
    /// - `image`: An image slug or numeric ID in the region.
    pub fn new(image: impl Into<String>) -> Self { Self(Body::default().with("image", image)) }
    pub fn ipv6(self, ipv6: impl Into<bool>) -> Self { Self(self.0.with("ipv6", ipv6)) }
    /// UUID of an existing subnet of `vpc`. Leave it out when a declared subnet lists this machine.
    pub fn subnet(self, subnet: impl Into<String>) -> Self { Self(self.0.with("subnet", subnet)) }
    /// VPC UUID. Omit to use the regional default VPC.
    pub fn vpc(self, vpc: impl Into<String>) -> Self { Self(self.0.with("vpc", vpc)) }
}

impl Droplet {
    /// Credential variable prefix for DigitalOcean.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// Image and network of the Droplet to create.
    pub fn launch(self, launch: impl Into<Launch>) -> Self { Self(self.0.with("launch", launch)) }
    /// A region slug. Omit it to discover the size in every offered region. Required with `launch`.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", region)) }
}

impl Postgres {
    /// Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.
    pub fn admits<Form>(self, admits: impl crate::Elements<crate::Admission, Form>) -> Self { Self(self.0.with_items("admits", admits)) }
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

impl Spaces {
    /// Credential variable prefix for the provider account.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

impl Vpc {
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

impl Zone {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    crate::origin! {}
    crate::resource_options! {}
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// A Droplet size and region.
///
/// Without `launch`, the plan prices the offering and creates nothing.
///
/// - `size`: The size slug of the Droplet.
#[track_caller]
pub fn droplet(size: impl Into<String>) -> Droplet { Droplet(Body::declared("droplet", Some("digitalocean.droplet"), None).with("size", size)) }

/// DigitalOcean Managed PostgreSQL.
///
/// Clusters take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files.
///
/// - `region`: The DigitalOcean region slug.
/// - `size`: The database plan size slug.
#[track_caller]
pub fn postgres(region: impl Into<String>, size: impl Into<String>) -> Postgres { Postgres(Body::declared("postgres", Some("digitalocean.postgres"), None).with("region", region).with("size", size)) }

/// DigitalOcean Spaces for app object storage.
///
/// Provisioning is unavailable.
///
/// - `region`: Provider region for the bucket.
#[track_caller]
pub fn spaces(region: impl Into<String>) -> Spaces { Spaces(Body::declared("spaces", Some("digitalocean.spaces"), None).with("region", region)) }

/// DigitalOcean VPC network in one region.
#[track_caller]
pub fn vpc(region: impl Into<String>) -> Vpc { Vpc(Body::declared("vpc", Some("digitalocean.vpc"), None).with("region", region)) }

/// DigitalOcean DNS zone in the account selected by the credentials.
///
/// - `domain`: Domain of the zone. The document writes it as `zone:<domain>`.
#[track_caller]
pub fn zone(domain: impl Into<String>) -> Zone { Zone(Body::declared("zone", Some("digitalocean.zone"), None).with_address("zone", domain)) }
