// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::record! {
    /// Image and network of a Compute Engine instance to create.
    Launch;
}

impl Launch {
    /// Assign a public IPv4 address.
    pub fn external_ip(self, external_ip: bool) -> Self { Self(self.0.with("externalIp", crate::declaration::Content::flag(external_ip))) }

    /// The source image resource path for the boot disk.
    pub fn image(self, image: impl Into<String>) -> Self { Self(self.0.with("image", crate::declaration::Content::text(image))) }

    /// An existing network resource path. Omit when a subnetwork identifies its network.
    pub fn network(self, network: impl Into<String>) -> Self { Self(self.0.with("network", crate::declaration::Content::text(network))) }

    /// An existing subnetwork resource path. Leave it out when a declared subnet lists this machine.
    pub fn subnetwork(self, subnetwork: impl Into<String>) -> Self { Self(self.0.with("subnetwork", crate::declaration::Content::text(subnetwork))) }
}

crate::declaration::handle! {
    /// A Compute Engine instance in a Google Cloud project and zone. Without `launch`, the plan prices the offering and creates nothing.
    Compute = crate::declaration::Kind { builder: "compute", tag: Some("google.compute"), identity: None, shared: None, segment: None, child: None };
}

impl Compute {
    /// Credential variable prefix for Google Cloud.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// Image and network of the instance to create.
    pub fn launch(self, launch: impl Into<Launch>) -> Self { Self(self.0.with("launch", Launch::into_content(launch.into()))) }

    /// The Compute Engine machine type name.
    pub fn machine_type(self, machine_type: impl Into<String>) -> Self { Self(self.0.with("machineType", crate::declaration::Content::text(machine_type))) }

    /// The Google Cloud project ID.
    pub fn project(self, project: impl Into<String>) -> Self { Self(self.0.with("project", crate::declaration::Content::text(project))) }

    /// The Compute Engine zone.
    pub fn zone(self, zone: impl Into<String>) -> Self { Self(self.0.with("zone", crate::declaration::Content::text(zone))) }
}

crate::declaration::handle! {
    /// Cloud SQL for PostgreSQL in a Google Cloud project and region. New servers require databases without extensions, schema files, queues or streams.
    CloudSql = crate::declaration::Kind { builder: "cloudSql", tag: Some("google.cloudSql"), identity: None, shared: None, segment: None, child: None };
}

impl CloudSql {
    /// Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.
    pub fn admits(self, admits: impl IntoIterator<Item = impl Into<crate::Admission>>) -> Self { Self(self.0.extended("admits", admits.into_iter().map(|item| crate::Admission::into_content(item.into())))) }

    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// The Google Cloud project ID.
    pub fn project(self, project: impl Into<String>) -> Self { Self(self.0.with("project", crate::declaration::Content::text(project))) }

    /// The Google Cloud region.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", crate::declaration::Content::text(region))) }

    /// The Cloud SQL instance tier.
    pub fn tier(self, tier: impl Into<String>) -> Self { Self(self.0.with("tier", crate::declaration::Content::text(tier))) }
}

crate::declaration::handle! {
    /// Google Cloud VPC network of a project. Each of its subnets states a region.
    Vpc = crate::declaration::Kind { builder: "vpc", tag: Some("google.vpc"), identity: None, shared: None, segment: None, child: None };
}

impl Vpc {
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }
}

crate::declaration::handle! {
    /// A Google Secret Manager version holding a JSON object of string values.
    SecretManager = crate::declaration::Kind { builder: "secretManager", tag: Some("google.secretManager"), identity: None, shared: None, segment: None, child: None };
}

impl SecretManager {
    /// Credential variable prefix. Omit to allow Google Application Default Credentials.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// API endpoint for a regional secret. Omit to use the global endpoint.
    pub fn endpoint(self, endpoint: impl Into<String>) -> Self { Self(self.0.with("endpoint", crate::declaration::Content::text(endpoint))) }

    /// Version number or alias. Omit to read latest.
    pub fn version(self, version: impl Into<String>) -> Self { Self(self.0.with("version", crate::declaration::Content::text(version))) }
}

crate::declaration::handle! {
    /// Existing Google Cloud Storage bucket.
    Storage = crate::declaration::Kind { builder: "storage", tag: Some("google.storage"), identity: None, shared: None, segment: None, child: None };
}

impl Storage {
    /// Credential variable prefix for the bucket's account.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }
}

crate::declaration::handle! {
    /// Cloud DNS public managed zone in its Google Cloud project. State its name or ID as `existing` or `adopt` when the project holds several zones of the domain.
    Dns = crate::declaration::Kind { builder: "dns", tag: Some("google.dns"), identity: Some("id"), shared: None, segment: None, child: None };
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

    pub fn project(self, project: impl Into<String>) -> Self { Self(self.0.with("project", crate::declaration::Content::text(project))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", crate::declaration::Content::flag(protect))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// A Compute Engine instance in a Google Cloud project and zone. Without `launch`, the plan prices the offering and creates nothing.
#[track_caller]
pub fn compute() -> Compute { Compute(crate::declaration::Declaration::new(&Compute::KIND)) }

/// Cloud SQL for PostgreSQL in a Google Cloud project and region. New servers require databases without extensions, schema files, queues or streams.
#[track_caller]
pub fn cloud_sql() -> CloudSql { CloudSql(crate::declaration::Declaration::new(&CloudSql::KIND)) }

/// Google Cloud VPC network of a project. Each of its subnets states a region.
#[track_caller]
pub fn vpc(project: impl Into<String>) -> Vpc { Vpc(crate::declaration::Declaration::new(&Vpc::KIND).with("project", crate::declaration::Content::text(project))) }

/// A Google Secret Manager version holding a JSON object of string values.
#[track_caller]
pub fn secret_manager(secret: impl Into<String>) -> SecretManager { SecretManager(crate::declaration::Declaration::new(&SecretManager::KIND).with("secret", crate::declaration::Content::text(secret))) }

/// Existing Google Cloud Storage bucket.
#[track_caller]
pub fn storage(bucket: impl Into<String>) -> Storage { Storage(crate::declaration::Declaration::new(&Storage::KIND).with("bucket", crate::declaration::Content::text(bucket))) }

/// Cloud DNS public managed zone in its Google Cloud project. State its name or ID as `existing` or `adopt` when the project holds several zones of the domain.
#[track_caller]
pub fn dns(domain: impl Into<String>) -> Dns { Dns(crate::declaration::Declaration::new(&Dns::KIND).with("id", crate::declaration::Content::address("zone", domain))) }
