// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::handle! {
    /// Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials.
    B2 = crate::declaration::Kind { builder: "b2", tag: Some("backblaze.b2"), identity: None, shared: None, segment: None, child: None };
}

impl B2 {
    /// Credential variable prefix for the bucket's account.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials.
#[track_caller]
pub fn b2(bucket: impl Into<String>) -> B2 { B2(crate::declaration::Declaration::new(&B2::KIND).with("bucket", crate::declaration::Content::text(bucket))) }
