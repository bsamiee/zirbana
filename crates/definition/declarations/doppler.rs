// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

use crate::declaration::Body;

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::types! {
    Project by project;
}

impl Project {
    /// Variable holding the Doppler token. Omit to read `DOPPLER_TOKEN`.
    pub fn token(self, token: impl Into<String>) -> Self { Self(self.0.with("token", token)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// Secret values of an existing Doppler project and config.
#[track_caller]
pub fn project(project: impl Into<String>, config: impl Into<String>) -> Project { Project(Body::declared("project", Some("doppler.project"), None).with("project", project).with("config", config)) }
