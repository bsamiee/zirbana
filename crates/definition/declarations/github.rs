// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::record! {
    EngineRelease;
}

impl EngineRelease {
    /// GitHub repository that publishes the engine release.
    pub fn repository(self, repository: impl Into<String>) -> Self { Self(self.0.with("repository", crate::declaration::Content::text(repository))) }

    /// GitHub Actions run ID with the private installation artifact. Omit to download the tagged release assets.
    pub fn run(self, run: impl Into<i64>) -> Self { Self(self.0.with("run", crate::declaration::Content::integer(run))) }

    /// Exact engine version, without the release tag's `v` prefix.
    pub fn version(self, version: impl Into<String>) -> Self { Self(self.0.with("version", crate::declaration::Content::text(version))) }
}

crate::declaration::record! {
    PreviewPolicy;
}

impl PreviewPolicy {
    /// Application secret source for previews. Keys are scoped to each preview's environment name.
    pub fn application_secrets(self, application_secrets: impl Into<crate::SecretSource>) -> Self { Self(self.0.with("applicationSecrets", crate::SecretSource::into_content(application_secrets.into()))) }

    /// Environment whose newest sanitized archive a new preview starts from. Omit to start with the schema and seeds.
    pub fn data(self, data: impl Into<crate::Environment>) -> Self { Self(self.0.with("data", crate::Environment::into_content(data.into()))) }

    /// Named environment to use as the preview template.
    pub fn environment(self, environment: impl Into<crate::Environment>) -> Self { Self(self.0.with("environment", crate::Environment::into_content(environment.into()))) }

    /// Maximum lifetime from pull request creation.
    pub fn lifetime(self, lifetime: impl Into<String>) -> Self { Self(self.0.with("lifetime", crate::declaration::Content::text(lifetime))) }

    /// Run the schedules of processes and queues in previews that start from `data`. Defaults to `false`, so no preview repeats what the original does by the clock.
    pub fn schedules(self, schedules: bool) -> Self { Self(self.0.with("schedules", crate::declaration::Content::flag(schedules))) }
}

crate::declaration::handle! {
    /// GitHub delivery settings. By default, use the Git repository's origin and default branch.
    Delivery = crate::declaration::Kind { builder: "delivery", tag: Some("github.delivery"), identity: None, shared: None, segment: None, child: None };
}

impl From<&Self> for Delivery {
    fn from(handle: &Self) -> Self { handle.clone() }
}

impl Delivery {
    /// Production branch, using the repository's default when omitted.
    pub fn branch(self, branch: impl Into<String>) -> Self { Self(self.0.with("branch", crate::declaration::Content::text(branch))) }

    /// Cron schedule for GitHub Actions to inspect drift and expire previews.
    pub fn drift(self, drift: impl Into<String>) -> Self { Self(self.0.with("drift", crate::declaration::Content::text(drift))) }

    /// Engine release to install. By default, install the release of the engine that generated the workflow.
    pub fn engine(self, engine: impl Into<EngineRelease>) -> Self { Self(self.0.with("engine", EngineRelease::into_content(engine.into()))) }

    /// Preview deployments for open pull requests and their expiration policy.
    pub fn preview(self, preview: impl Into<PreviewPolicy>) -> Self { Self(self.0.with("preview", PreviewPolicy::into_content(preview.into()))) }

    /// Repository owned by the named GitHub user or organization.
    pub fn repository(self, repository: impl Into<String>) -> Self { Self(self.0.with("repository", crate::declaration::Content::text(repository))) }

    /// GitHub Actions runner label for the workflow.
    pub fn runner(self, runner: impl Into<String>) -> Self { Self(self.0.with("runner", crate::declaration::Content::text(runner))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// GitHub delivery settings. By default, use the Git repository's origin and default branch.
#[track_caller]
pub fn delivery(production: impl Into<crate::Environment>) -> Delivery { Delivery(crate::declaration::Declaration::new(&Delivery::KIND).with("production", crate::Environment::into_content(production.into()))) }
