// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

use crate::declaration::Body;

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::types! {
    Tunnel by tunnel;
    ObjectStorage by object_storage;
    R2 by r2;
    Zone by zone;
}

impl Tunnel {
    crate::origin! {}
    crate::resource_options! {}
    /// Enable Cloudflare caching where the origin's response permits it.
    pub fn cache(self, cache: impl Into<bool>) -> Self { Self(self.0.with("cache", cache)) }
    /// Credential prefix for the account managing this tunnel.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

impl R2 {
    /// Credential variable prefix for the bucket's account.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

impl Zone {
    /// Address in a definition, as commands, plans and records name it.
    pub fn address(&self) -> String { self.0.address() }
    crate::origin! {}
    crate::resource_options! {}
    /// The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain.
    pub fn account(self, account: impl Into<String>) -> Self { Self(self.0.with("account", account)) }
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// Publish the route through a Cloudflare tunnel.
#[track_caller]
pub fn tunnel() -> Tunnel { Tunnel(Body::declared("tunnel", Some("cloudflare.tunnel"), None)) }

/// Cloudflare R2 for app object storage. Provisioning is unavailable.
#[track_caller]
pub fn object_storage() -> ObjectStorage { ObjectStorage(Body::declared("object_storage", Some("cloudflare.objectStorage"), None)) }

/// Existing Cloudflare R2 bucket.
///
/// Authenticate with R2 S3 credentials.
///
/// - `bucket`: Provider-assigned bucket name.
#[track_caller]
pub fn r2(bucket: impl Into<String>) -> R2 { R2(Body::declared("r2", Some("cloudflare.r2"), None).with("bucket", bucket)) }

/// Cloudflare zone located by exact domain and optional account.
///
/// - `domain`: Domain of the zone. The document writes it as `zone:<domain>`.
#[track_caller]
pub fn zone(domain: impl Into<String>) -> Zone { Zone(Body::declared("zone", Some("cloudflare.zone"), None).with_address("zone", domain)) }
