// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::handle! {
    /// Tailscale network that already connects the machines.
    Tailnet = crate::declaration::Kind { builder: "tailnet", tag: Some("tailscale.tailnet"), identity: None, shared: None, segment: None, child: None };
}

impl Tailnet {
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", crate::declaration::Content::text(credential))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// Tailscale network that already connects the machines.
#[track_caller]
pub fn tailnet(tailnet: impl Into<String>) -> Tailnet { Tailnet(crate::declaration::Declaration::new(&Tailnet::KIND).with("tailnet", crate::declaration::Content::text(tailnet))) }
