use itertools::Itertools;
use serde::{Deserialize, Serialize};
use url::Url;
use zirbana_code_hosts::github::{CommitState, DeploymentState, GitHub};
use zirbana_provisioning::errors::StepError;

use crate::releases::{Outcome, Unfinished};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
pub enum Phase {
    #[display("planned")]
    Planned,
    #[display("under way")]
    Applying,
    #[display("ended before its release was complete")]
    Interrupted,
    #[display("waits: {_0}")]
    Waiting(String),
    #[display("failed: {_0}")]
    Failed(String),
    #[display("succeeded")]
    Succeeded(Option<Url>),
    #[display("succeeded")]
    Retired,
}

impl Phase {
    pub fn of(outcome: &Outcome, endpoint: Option<Url>) -> Self {
        let unfinished = outcome.unfinished.iter().map(|(address, unfinished)| match unfinished {
            Unfinished::Failed(error) if error.awaited().is_some() || error.is_cancelled() => (3, Self::Waiting(format!("{address}: {error}"))),
            Unfinished::Failed(error) => (0, Self::Failed(format!("{address}: {error}"))),
            Unfinished::Withheld(needs) if needs.is_empty() => (2, Self::Failed(format!("the run stopped before {address}"))),
            Unfinished::Rolling(rollout) => (3, Self::Waiting(format!("{address}: {rollout}"))),
            Unfinished::Withheld(needs) => (4, Self::Waiting(format!("{address} needs {}", needs.keys().format(", ")))),
        });
        let failures = outcome.failures.iter().map(|error| (1, Self::Failed(error.to_string())));
        unfinished.chain(failures).min_by_key(|(rank, _)| *rank).map_or(Self::Succeeded(endpoint), |(_, phase)| phase)
    }

    // --- [TRANSITIONS]

    pub fn corrected(&self, release: &ReleaseState) -> Option<Self> {
        match (self, release) {
            (Self::Retired, _) | (Self::Succeeded(_), ReleaseState::Serving(_) | ReleaseState::Open | ReleaseState::Absent) => None,
            (Self::Succeeded(_), ReleaseState::Returned(_)) | (_, ReleaseState::Replaced) => Some(Self::Retired),
            (_, ReleaseState::Serving(endpoint)) => Some(Self::Succeeded(endpoint.clone())),
            (Self::Failed(_), _) | (Self::Waiting(_), ReleaseState::Open) | (Self::Interrupted, ReleaseState::Open | ReleaseState::Absent) => None,
            (_, ReleaseState::Returned(cause)) => Some(Self::Failed(cause.clone())),
            (Self::Planned | Self::Applying | Self::Waiting(_), ReleaseState::Open | ReleaseState::Absent) => Some(Self::Interrupted),
        }
    }

    // --- [STATUSES]

    pub(super) const fn states(&self) -> (Option<DeploymentState>, Option<CommitState>) {
        match self {
            Self::Planned => (None, Some(CommitState::Pending)),
            Self::Applying => (Some(DeploymentState::InProgress), None),
            Self::Waiting(_) => (Some(DeploymentState::InProgress), Some(CommitState::Pending)),
            Self::Interrupted => (Some(DeploymentState::Error), Some(CommitState::Error)),
            Self::Failed(_) => (Some(DeploymentState::Failure), Some(CommitState::Failure)),
            Self::Succeeded(_) => (Some(DeploymentState::Success), Some(CommitState::Success)),
            Self::Retired => (Some(DeploymentState::Inactive), Some(CommitState::Success)),
        }
    }

    pub(super) fn description(&self) -> String { format!("Delivery {self}").chars().take(GitHub::DESCRIPTION_LIMIT).collect() }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReleaseState {
    Open,
    Returned(String),
    Serving(Option<Url>),
    Replaced,
    Absent,
}
