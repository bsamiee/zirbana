// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [OPERATIONS] ----------------------------------------------------------------------

crate::declaration::handle! {
    /// Publish the route through a Cloudflare tunnel.
    pub fn tunnel() -> Tunnel {
        kind { tag: "cloudflare.tunnel" }
        options {
            /// Native ID of an existing object to take over. The engine then manages it as one it created.
            adopt: String;
            /// Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
            aliases: [String];
            /// Enable Cloudflare caching where the origin's response permits it.
            cache: bool;
            /// Credential prefix for the account managing this tunnel.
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

crate::declaration::handle! {
    /// Cloudflare R2 for app object storage. Provisioning is unavailable.
    pub fn object_storage() -> ObjectStorage {
        kind { tag: "cloudflare.objectStorage" }
    }
}

crate::declaration::handle! {
    /// Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials.
    pub fn r2(
        /// Provider-assigned bucket name.
        bucket: String,
    ) -> R2 {
        kind { tag: "cloudflare.r2" }
        options {
            /// Credential variable prefix for the bucket's account.
            credential: String;
        }
    }
}

crate::declaration::handle! {
    /// Cloudflare zone located by exact domain and optional account.
    pub fn zone(
        /// Domain of the zone. The document writes it as `zone:<domain>`.
        domain = "id": String => address("zone"),
    ) -> Zone {
        kind { tag: "cloudflare.zone" }
        options {
            /// The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain.
            account: String;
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
