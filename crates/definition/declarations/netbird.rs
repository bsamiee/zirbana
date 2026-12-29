// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::handle! {
    /// NetBird network that already connects the machines.
    Network = crate::declaration::Kind { builder: "network", tag: Some("netbird.network"), identity: None, shared: None, segment: None, child: None };
}

impl Network {
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// NetBird network that already connects the machines.
#[track_caller]
pub fn network(endpoint: impl Into<String>) -> Network { Network(crate::declaration::Declaration::new(&Network::KIND).with("endpoint", crate::declaration::Content::text(endpoint))) }
