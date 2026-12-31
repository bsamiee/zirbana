// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

use crate::declaration::Body;

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::types! {
    /// Image and network of a Compute Engine instance to create.
    Launch from serde_json::Value;
    /// Region or zone that keeps the files of a Filestore instance.
    Location;
    Compute by compute;
    Filestore by filestore;
    CloudSql by cloud_sql;
    Vpc by vpc;
    SecretManager by secret_manager;
    Storage by storage;
    Dns by dns;
}

impl Launch {
    /// - `image`: The source image resource path for the boot disk.
    pub fn new(image: impl Into<String>) -> Self { Self(Body::default().with("image", image)) }
    /// Assign a public IPv4 address.
    pub fn external_ip(self, external_ip: impl Into<bool>) -> Self { Self(self.0.with("externalIp", external_ip)) }
    /// An existing network resource path. Omit when a subnetwork identifies its network.
    pub fn network(self, network: impl Into<String>) -> Self { Self(self.0.with("network", network)) }
    /// An existing subnetwork resource path. Leave it out when a declared subnet lists this machine.
    pub fn subnetwork(self, subnetwork: impl Into<String>) -> Self { Self(self.0.with("subnetwork", subnetwork)) }
}

impl Location {
    /// Keep the files in several zones of a region, such as `europe-west3`.
    pub fn region(region: impl Into<String>) -> Self { Self(Body::default().with("region", region)) }
    /// Keep the files in one zone, such as `europe-west3-a`.
    pub fn zone(zone: impl Into<String>) -> Self { Self(Body::default().with("zone", zone)) }
}

impl Compute {
    /// Credential variable prefix for Google Cloud.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// Image and network of the instance to create.
    pub fn launch(self, launch: impl Into<Launch>) -> Self { Self(self.0.with("launch", launch)) }
}

impl Filestore {
    crate::origin! {}
    /// Credential variable prefix for Google Cloud.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// Provisioned IOPS, for a tier and size that take them. Omit to let the size decide.
    pub fn iops(self, iops: impl Into<i64>) -> Self { Self(self.0.with("iops", iops)) }
    /// An existing network resource path to mount the instance from. Leave it out when a declared network holds the machines that mount it.
    pub fn network(self, network: impl Into<String>) -> Self { Self(self.0.with("network", network)) }
    /// Name of an allocated address range for private services access. Omit to peer the instance with the network directly.
    pub fn reserved_range(self, reserved_range: impl Into<String>) -> Self { Self(self.0.with("reservedRange", reserved_range)) }
    /// Capacity. Required for a new instance. A larger size grows it.
    pub fn size(self, size: impl Into<String>) -> Self { Self(self.0.with("size", size)) }
    /// Service tier as Google names it, such as `ENTERPRISE`. Omit for the regional tier in a region and the zonal one in a zone.
    pub fn tier(self, tier: impl Into<String>) -> Self { Self(self.0.with("tier", tier)) }
}

impl CloudSql {
    /// Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.
    pub fn admits<Form>(self, admits: impl crate::Elements<crate::Admission, Form>) -> Self { Self(self.0.with_items("admits", admits)) }
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

impl Vpc {
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

impl SecretManager {
    /// Credential variable prefix. Omit to allow Google Application Default Credentials.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// API endpoint for a regional secret. Omit to use the global endpoint.
    pub fn endpoint(self, endpoint: impl Into<String>) -> Self { Self(self.0.with("endpoint", endpoint)) }
    /// Version number or alias. Omit to read latest.
    pub fn version(self, version: impl Into<String>) -> Self { Self(self.0.with("version", version)) }
}

impl Storage {
    /// Credential variable prefix for the bucket's account.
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

/// A Compute Engine instance in a Google Cloud project and zone.
///
/// Without `launch`, the plan prices the offering and creates nothing.
///
/// - `project`: The Google Cloud project ID.
/// - `zone`: The Compute Engine zone.
/// - `machine_type`: The Compute Engine machine type name.
#[track_caller]
pub fn compute(project: impl Into<String>, zone: impl Into<String>, machine_type: impl Into<String>) -> Compute { Compute(Body::declared("compute", Some("google.compute"), None).with("project", project).with("zone", zone).with("machineType", machine_type)) }

/// Filestore instance in a Google Cloud project.
///
/// - `project`: The Google Cloud project ID.
/// - `location`: Region or zone that keeps the files.
#[track_caller]
pub fn filestore(project: impl Into<String>, location: impl Into<Location>) -> Filestore { Filestore(Body::declared("filestore", Some("google.filestore"), None).with("project", project).with("location", location)) }

/// Cloud SQL for PostgreSQL in a Google Cloud project and region.
///
/// Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files.
///
/// - `project`: The Google Cloud project ID.
/// - `region`: The Google Cloud region.
/// - `tier`: The Cloud SQL instance tier.
#[track_caller]
pub fn cloud_sql(project: impl Into<String>, region: impl Into<String>, tier: impl Into<String>) -> CloudSql { CloudSql(Body::declared("cloud_sql", Some("google.cloudSql"), None).with("project", project).with("region", region).with("tier", tier)) }

/// Google Cloud VPC network of a project. Each of its subnets states a region.
#[track_caller]
pub fn vpc(project: impl Into<String>) -> Vpc { Vpc(Body::declared("vpc", Some("google.vpc"), None).with("project", project)) }

/// A Google Secret Manager version holding a JSON object of string values.
///
/// - `secret`: Full secret resource name, such as projects/my-project/secrets/application.
#[track_caller]
pub fn secret_manager(secret: impl Into<String>) -> SecretManager { SecretManager(Body::declared("secret_manager", Some("google.secretManager"), None).with("secret", secret)) }

/// Existing Google Cloud Storage bucket.
///
/// - `bucket`: Provider-assigned bucket name.
#[track_caller]
pub fn storage(bucket: impl Into<String>) -> Storage { Storage(Body::declared("storage", Some("google.storage"), None).with("bucket", bucket)) }

/// Cloud DNS public managed zone in its Google Cloud project.
///
/// State its name or ID as `existing` or `adopt` when the project holds several zones of the domain.
///
/// - `domain`: Domain of the zone. The document writes it as `zone:<domain>`.
#[track_caller]
pub fn dns(domain: impl Into<String>, project: impl Into<String>) -> Dns { Dns(Body::declared("dns", Some("google.dns"), None).with_address("zone", domain).with("project", project)) }
