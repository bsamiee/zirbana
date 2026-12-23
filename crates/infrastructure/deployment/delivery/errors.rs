use zirbana::names::Name;

use super::github::GitHubError;
use super::preview::PreviewError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum DeliveryError {
    #[error(transparent)]
    GitHub(#[from] GitHubError),
    #[error(transparent)]
    Preview(#[from] PreviewError),
    #[error("could not identify a GitHub repository; supply --repository owner/name")]
    Repository,
    #[error("select an environment or declare GitHub delivery")]
    Environment,
    #[error("declare a GitHub Actions runner or pass its label to --runner")]
    Runner,
    #[error("GitHub event {0} does not select a delivery operation")]
    Event(String),
    #[error("could not read the GitHub event's payload")]
    EventPayload(#[source] serde_path_to_error::Error<serde_json::Error>),
    #[error("the selected GitHub revision changed while delivery prepared it")]
    RevisionAdvanced,
    #[error("the applied release has no GitHub source receipt")]
    UnrecordedRelease,
    #[error("the checkout read backend {actual}, expected {expected}")]
    CheckoutBackend { expected: Name, actual: Name },
    #[error("a preview template and lifetime must be provided together")]
    PreviewSettings,
}
