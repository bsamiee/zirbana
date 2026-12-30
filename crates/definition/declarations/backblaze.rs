// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [OPERATIONS] ----------------------------------------------------------------------

crate::declaration::handle! {
    /// Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials.
    pub fn b2(
        /// Provider-assigned bucket name.
        bucket: String,
    ) -> B2 {
        kind { tag: "backblaze.b2" }
        options {
            /// Credential variable prefix for the bucket's account.
            credential: String;
        }
    }
}
