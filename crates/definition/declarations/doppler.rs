// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [OPERATIONS] ----------------------------------------------------------------------

crate::declaration::handle! {
    /// Secret values of an existing Doppler project and config.
    pub fn project(project: String, config: String) -> Project {
        kind { tag: "doppler.project" }
        options {
            /// Variable holding the Doppler token. Omit to read `DOPPLER_TOKEN`.
            token: String;
        }
    }
}
