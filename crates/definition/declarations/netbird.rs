// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [OPERATIONS] ----------------------------------------------------------------------

crate::declaration::handle! {
    /// NetBird network, hosted or on your own server.
    pub fn network(
        /// Management API root over HTTPS, including its API path. Hosted and self-managed endpoints use the same contract.
        endpoint: String,
    ) -> Network {
        kind { tag: "netbird.network" }
        options {
            credential: String;
            /// Names of the groups that machines join. Policies of the network admit these groups.
            groups: [String];
        }
    }
}
