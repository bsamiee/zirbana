// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::handle! {
    /// Secret values of an existing Doppler project and config.
    Project = crate::declaration::Kind { builder: "project", tag: Some("doppler.project"), identity: None, shared: None, segment: None, child: None };
}

impl Project {
    /// Variable holding the Doppler token. Omit to read `DOPPLER_TOKEN`.
    pub fn token(self, token: impl Into<String>) -> Self { Self(self.0.with("token", crate::declaration::Content::text(token))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// Secret values of an existing Doppler project and config.
#[track_caller]
pub fn project(project: impl Into<String>, config: impl Into<String>) -> Project { Project(crate::declaration::Declaration::new(&Project::KIND).with("project", crate::declaration::Content::text(project)).with("config", crate::declaration::Content::text(config))) }
