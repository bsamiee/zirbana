// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [OPERATIONS] ----------------------------------------------------------------------

crate::declaration::handle! {
    /// Tailscale network, reached with the account that owns it.
    pub fn tailnet(tailnet: String) -> Tailnet {
        kind { tag: "tailscale.tailnet" }
        options {
            credential: String;
            /// Tags with which machines join. The policy file of the tailnet has to name an owner for each. Without a tag, a machine belongs to the user of the credential, and its login expires.
            tags: [String];
        }
    }
}
