// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

use crate::declaration::Body;

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::types! {
    B2 by b2;
}

impl B2 {
    /// Credential variable prefix for the bucket's account.
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// Existing Backblaze B2 bucket for backups.
///
/// The bucket region comes from the account credentials.
///
/// - `bucket`: Provider-assigned bucket name.
#[track_caller]
pub fn b2(bucket: impl Into<String>) -> B2 { B2(Body::declared("b2", Some("backblaze.b2"), None).with("bucket", bucket)) }
