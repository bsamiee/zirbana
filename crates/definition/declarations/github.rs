// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

#![cfg_attr(rustfmt, rustfmt::skip)]

use crate::declaration::Body;

// --- [TYPES] ---------------------------------------------------------------------------

crate::declaration::types! {
    EngineRelease from serde_json::Value;
    PreviewPolicy from serde_json::Value;
    Delivery by delivery;
}

impl EngineRelease {
    /// - `repository`: GitHub repository that publishes the engine release.
    /// - `version`: Exact engine version, without the release tag's `v` prefix.
    pub fn new(repository: impl Into<String>, version: impl Into<String>) -> Self { Self(Body::default().with("repository", repository).with("version", version)) }
    /// GitHub Actions run ID with the private installation artifact. Omit to download the tagged release assets.
    pub fn run(self, run: impl Into<i64>) -> Self { Self(self.0.with("run", run)) }
}

impl PreviewPolicy {
    /// - `environment`: Named environment to use as the preview template.
    /// - `lifetime`: Maximum lifetime from pull request creation.
    pub fn new(environment: impl Into<crate::Environment>, lifetime: impl Into<String>) -> Self { Self(Body::default().with("environment", environment).with("lifetime", lifetime)) }
    /// Application secret source for previews. Keys are scoped to each preview's environment name.
    pub fn application_secrets(self, application_secrets: impl Into<crate::SecretSource>) -> Self { Self(self.0.with("applicationSecrets", application_secrets)) }
    /// Environment whose newest sanitized archive a new preview starts from. Omit to start with the schema and seeds.
    pub fn data(self, data: impl Into<crate::Environment>) -> Self { Self(self.0.with("data", data)) }
    /// Run the schedules of processes and queues in previews that start from `data`. Defaults to `false`, so no preview repeats what the original does by the clock.
    pub fn schedules(self, schedules: impl Into<bool>) -> Self { Self(self.0.with("schedules", schedules)) }
}

impl Delivery {
    /// Production branch, using the repository's default when omitted.
    pub fn branch(self, branch: impl Into<String>) -> Self { Self(self.0.with("branch", branch)) }
    /// Cron schedule for GitHub Actions to inspect drift and expire previews.
    pub fn drift(self, drift: impl Into<String>) -> Self { Self(self.0.with("drift", drift)) }
    /// Engine release to install. By default, install the release of the engine that generated the workflow.
    pub fn engine(self, engine: impl Into<EngineRelease>) -> Self { Self(self.0.with("engine", engine)) }
    /// Preview deployments for open pull requests and their expiration policy.
    pub fn preview(self, preview: impl Into<PreviewPolicy>) -> Self { Self(self.0.with("preview", preview)) }
    /// Repository owned by the named GitHub user or organization.
    pub fn repository(self, repository: impl Into<String>) -> Self { Self(self.0.with("repository", repository)) }
    /// GitHub Actions runner label for the workflow.
    pub fn runner(self, runner: impl Into<String>) -> Self { Self(self.0.with("runner", runner)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

/// GitHub delivery settings.
///
/// By default, use the Git repository's origin and default branch.
///
/// - `production`: Environment deployed when a revision reaches the production branch.
#[track_caller]
pub fn delivery(production: impl Into<crate::Environment>) -> Delivery { Delivery(Body::declared("delivery", Some("github.delivery"), None).with("production", production)) }
