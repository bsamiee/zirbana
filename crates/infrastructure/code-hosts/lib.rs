#![feature(array_try_map, default_field_values)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod actions;
mod checkout;
mod github;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use checkout::origin;
pub use github::{Comment, Commit, CommitState, DeploymentState, GitHub, GitHubError, Origin, PublicationAttempt, PullRequest, Revision};
