// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::record! {
    /// Image and network of a Droplet to create.
    Launch;
}

impl Launch {
    /// An image slug or numeric ID in the region.
    pub fn image(self, image: impl Into<String>) -> Self { Self(self.0.with("image", crate::declaration::Content::text(image))) }

    pub fn ipv6(self, ipv6: bool) -> Self { Self(self.0.with("ipv6", crate::declaration::Content::flag(ipv6))) }

    /// UUID of an existing subnet of `vpc`. Leave it out when a declared subnet lists this machine.
    pub fn subnet(self, subnet: impl Into<String>) -> Self { Self(self.0.with("subnet", crate::declaration::Content::text(subnet))) }

    /// VPC UUID. Omit to use the regional default VPC.
    pub fn vpc(self, vpc: impl Into<String>) -> Self { Self(self.0.with("vpc", crate::declaration::Content::text(vpc))) }
}

crate::declaration::handle! {
    /// A Droplet size and region. Without `launch`, the plan prices the offering and creates nothing.
    Droplet = crate::declaration::Kind { builder: "droplet", tag: Some("digitalocean.droplet"), identity: None, shared: None, segment: None, child: None };
}

impl Droplet {
    /// Credential variable prefix for DigitalOcean.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// Image and network of the Droplet to create.
    pub fn launch(self, launch: impl Into<Launch>) -> Self { Self(self.0.with("launch", Launch::into_content(launch.into()))) }

    /// A region slug. Omit it to discover the size in every offered region. Required with `launch`.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", crate::declaration::Content::text(region))) }

    /// The size slug of the Droplet.
    pub fn size(self, size: impl Into<String>) -> Self { Self(self.0.with("size", crate::declaration::Content::text(size))) }
}

crate::declaration::handle! {
    /// DigitalOcean Managed PostgreSQL. New clusters require databases without extensions, schema files, queues or streams.
    Postgres = crate::declaration::Kind { builder: "postgres", tag: Some("digitalocean.postgres"), identity: None, shared: None, segment: None, child: None };
}

impl Postgres {
    /// Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.
    pub fn admits(self, admits: impl IntoIterator<Item = impl Into<crate::Admission>>) -> Self { Self(self.0.extended("admits", admits.into_iter().map(|item| crate::Admission::into_content(item.into())))) }

    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// The DigitalOcean region slug.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", crate::declaration::Content::text(region))) }

    /// The database plan size slug.
    pub fn size(self, size: impl Into<String>) -> Self { Self(self.0.with("size", crate::declaration::Content::text(size))) }
}

crate::declaration::handle! {
    /// DigitalOcean Spaces for app object storage. Provisioning is unavailable.
    Spaces = crate::declaration::Kind { builder: "spaces", tag: Some("digitalocean.spaces"), identity: None, shared: None, segment: None, child: None };
}

impl Spaces {
    /// Credential variable prefix for the provider account.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// Provider region for the bucket.
    pub fn region(self, region: impl Into<String>) -> Self { Self(self.0.with("region", crate::declaration::Content::text(region))) }
}

crate::declaration::handle! {
    /// DigitalOcean VPC network in one region.
    Vpc = crate::declaration::Kind { builder: "vpc", tag: Some("digitalocean.vpc"), identity: None, shared: None, segment: None, child: None };
}

impl Vpc {
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }
}

crate::declaration::handle! {
    /// DigitalOcean DNS zone in the account selected by the credentials.
    Zone = crate::declaration::Kind { builder: "zone", tag: Some("digitalocean.zone"), identity: Some("id"), shared: None, segment: None, child: None };
}

impl Zone {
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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// A Droplet size and region. Without `launch`, the plan prices the offering and creates nothing.
#[track_caller]
pub fn droplet() -> Droplet { Droplet(crate::declaration::Declaration::new(&Droplet::KIND)) }

/// DigitalOcean Managed PostgreSQL. New clusters require databases without extensions, schema files, queues or streams.
#[track_caller]
pub fn postgres() -> Postgres { Postgres(crate::declaration::Declaration::new(&Postgres::KIND)) }

/// DigitalOcean Spaces for app object storage. Provisioning is unavailable.
#[track_caller]
pub fn spaces() -> Spaces { Spaces(crate::declaration::Declaration::new(&Spaces::KIND)) }

/// DigitalOcean VPC network in one region.
#[track_caller]
pub fn vpc(region: impl Into<String>) -> Vpc { Vpc(crate::declaration::Declaration::new(&Vpc::KIND).with("region", crate::declaration::Content::text(region))) }

/// DigitalOcean DNS zone in the account selected by the credentials.
#[track_caller]
pub fn zone(domain: impl Into<String>) -> Zone { Zone(crate::declaration::Declaration::new(&Zone::KIND).with("id", crate::declaration::Content::address("zone", domain))) }
