// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

use crate::declaration::Body;

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::types! {
    Tailnet by tailnet;
}

impl Tailnet {
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// Tags with which machines join. The policy file of the tailnet has to name an owner for each. Without a tag, a machine belongs to the user of the credential, and its login expires.
    pub fn tags<Form>(self, tags: impl crate::Elements<String, Form>) -> Self { Self(self.0.with_items("tags", tags)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// Tailscale network, reached with the account that owns it.
#[track_caller]
pub fn tailnet(tailnet: impl Into<String>) -> Tailnet { Tailnet(Body::declared("tailnet", Some("tailscale.tailnet"), None).with("tailnet", tailnet)) }
