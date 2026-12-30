// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::record! {
    EngineRelease(
        /// GitHub repository that publishes the engine release.
        repository: String,
        /// Exact engine version, without the release tag's `v` prefix.
        version: String,
    ) {
        /// GitHub Actions run ID with the private installation artifact. Omit to download the tagged release assets.
        run: i64;
    }
}

crate::declaration::record! {
    PreviewPolicy(
        /// Named environment to use as the preview template.
        environment: crate::Environment,
        /// Maximum lifetime from pull request creation.
        lifetime: String,
    ) {
        /// Application secret source for previews. Keys are scoped to each preview's environment name.
        application_secrets = "applicationSecrets": crate::SecretSource;
        /// Environment whose newest sanitized archive a new preview starts from. Omit to start with the schema and seeds.
        data: crate::Environment;
        /// Run the schedules of processes and queues in previews that start from `data`. Defaults to `false`, so no preview repeats what the original does by the clock.
        schedules: bool;
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

crate::declaration::handle! {
    /// GitHub delivery settings. By default, use the Git repository's origin and default branch.
    pub fn delivery(
        /// Environment deployed when a revision reaches the production branch.
        production: crate::Environment,
    ) -> Delivery {
        kind { tag: "github.delivery" }
        options {
            /// Production branch, using the repository's default when omitted.
            branch: String;
            /// Cron schedule for GitHub Actions to inspect drift and expire previews.
            drift: String;
            /// Engine release to install. By default, install the release of the engine that generated the workflow.
            engine: EngineRelease;
            /// Preview deployments for open pull requests and their expiration policy.
            preview: PreviewPolicy;
            /// Repository owned by the named GitHub user or organization.
            repository: String;
            /// GitHub Actions runner label for the workflow.
            runner: String;
        }
    }
}
