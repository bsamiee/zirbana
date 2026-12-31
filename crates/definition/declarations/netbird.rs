// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

use crate::declaration::Body;

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::types! {
    Network by network;
}

impl Network {
    pub fn credential(self, credential: impl Into<String>) -> Self { Self(self.0.with("credential", credential)) }
    /// Names of the groups that machines join. Policies of the network admit these groups.
    pub fn groups<Form>(self, groups: impl crate::Elements<String, Form>) -> Self { Self(self.0.with_items("groups", groups)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// NetBird network, hosted or on your own server.
///
/// - `endpoint`: Management API root over HTTPS, including its API path. Hosted and self-managed endpoints use the same contract.
#[track_caller]
pub fn network(endpoint: impl Into<String>) -> Network { Network(Body::declared("network", Some("netbird.network"), None).with("endpoint", endpoint)) }
