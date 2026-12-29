// --- [MODULES] -------------------------------------------------------------------------

mod checkout;
mod github;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use checkout::origin;
pub use github::{Commit, CommitState, DeploymentState, GitHub, GitHubError, Origin, PublicationAttempt, PullRequest, Revision};
