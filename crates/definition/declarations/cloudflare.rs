// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::handle! {
    /// Publish the route through a Cloudflare tunnel.
    Tunnel = crate::declaration::Kind { builder: "tunnel", tag: Some("cloudflare.tunnel"), identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Tunnel {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Tunnel {
    /// Native ID of an existing object to take over. The engine then manages it as one it created.
    pub fn adopt(self, adopt: impl Into<String>) -> Self { Self(self.0.with("adopt", crate::declaration::Content::text(adopt))) }

    /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
    pub fn aliases(self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self { Self(self.0.extended("aliases", aliases.into_iter().map(|item| crate::declaration::Content::text(item)))) }

    /// Enable Cloudflare caching where the origin's response permits it.
    pub fn cache(self, cache: bool) -> Self { Self(self.0.with("cache", crate::declaration::Content::flag(cache))) }

    /// Credential prefix for the account managing this tunnel.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }

    /// Native ID of an object to read. The engine uses it and never changes or removes it.
    pub fn existing(self, existing: impl Into<String>) -> Self { Self(self.0.with("existing", crate::declaration::Content::text(existing))) }

    /// UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
    pub fn mark(self, mark: impl Into<String>) -> Self { Self(self.0.with("mark", crate::declaration::Content::text(mark))) }

    /// Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    pub fn protect(self, protect: bool) -> Self { Self(self.0.with("protect", crate::declaration::Content::flag(protect))) }
}

crate::declaration::handle! {
    /// Cloudflare R2 for app object storage. Provisioning is unavailable.
    ObjectStorage = crate::declaration::Kind { builder: "objectStorage", tag: Some("cloudflare.objectStorage"), identity: None, shared: None, segment: None, child: None };
}

crate::declaration::handle! {
    /// Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials.
    R2 = crate::declaration::Kind { builder: "r2", tag: Some("cloudflare.r2"), identity: None, shared: None, segment: None, child: None };
}

impl R2 {
    /// Credential variable prefix for the bucket's account.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }
}

crate::declaration::handle! {
    /// Cloudflare zone located by exact domain and optional account.
    Zone = crate::declaration::Kind { builder: "zone", tag: Some("cloudflare.zone"), identity: Some("id"), shared: None, segment: None, child: None };
}

impl Zone {
    /// The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain.
    pub fn account(self, account: impl Into<String>) -> Self { Self(self.0.with("account", crate::declaration::Content::text(account))) }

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

/// Publish the route through a Cloudflare tunnel.
#[track_caller]
pub fn tunnel() -> Tunnel { Tunnel(crate::declaration::Declaration::new(&Tunnel::KIND)) }

/// Cloudflare R2 for app object storage. Provisioning is unavailable.
#[track_caller]
pub fn object_storage() -> ObjectStorage { ObjectStorage(crate::declaration::Declaration::new(&ObjectStorage::KIND)) }

/// Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials.
#[track_caller]
pub fn r2(bucket: impl Into<String>) -> R2 { R2(crate::declaration::Declaration::new(&R2::KIND).with("bucket", crate::declaration::Content::text(bucket))) }

/// Cloudflare zone located by exact domain and optional account.
#[track_caller]
pub fn zone(domain: impl Into<String>) -> Zone { Zone(crate::declaration::Declaration::new(&Zone::KIND).with("id", crate::declaration::Content::address("zone", domain))) }
