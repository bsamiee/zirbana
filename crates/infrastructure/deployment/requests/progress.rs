use core::{fmt, time::Duration};
use std::collections::BTreeSet;

use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::{names::Name, reference::Address};
use zirbana_monitoring::storage::SlackRetry;
use zirbana_object_storage::RestoreConditions;

use super::{Failure, SuggestedCall};
use crate::runs::RunEvent;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
#[schemars(rename = "Progress")]
pub enum Progress<C = SuggestedCall> {
    Session {
        #[schemars(with = "crate::development::Session")]
        value: serde_json::Value,
    },
    Run {
        environment: Name,
        id: Uuid,
    },
    SlackRetry(SlackRetry),
    BucketRestore {
        address: Address,
        conditions: RestoreConditions,
    },
    RunEvent {
        environment: Name,
        id: Uuid,
        #[serde(flatten)]
        event: RunEvent<C>,
    },
    Change {
        address: Address,
        phase: Phase<C>,
    },
}

impl<C> Progress<C> {
    #[must_use]
    pub fn map_next<D>(self, map: impl FnOnce(C) -> D) -> Progress<D> {
        match self {
            Self::Session { value } => Progress::Session { value },
            Self::Run { environment, id } => Progress::Run { environment, id },
            Self::SlackRetry(retry) => Progress::SlackRetry(retry),
            Self::BucketRestore { address, conditions } => Progress::BucketRestore { address, conditions },
            Self::RunEvent { environment, id, event } => Progress::RunEvent { environment, id, event: event.map_next(map) },
            Self::Change { address, phase } => Progress::Change { address, phase: phase.map_next(map) },
        }
    }

    pub fn trace(&self) {
        match self {
            Self::Change { phase: Phase::Failed { .. }, .. } | Self::SlackRetry(_) | Self::BucketRestore { .. } => tracing::warn!(event = %self),
            Self::Session { .. } | Self::Run { .. } | Self::RunEvent { .. } | Self::Change { .. } => tracing::info!(event = %self),
        }
    }
}

impl<C> fmt::Display for Progress<C> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session { .. } => out.write_str("local session updated"),
            Self::Run { environment, id } => write!(out, "run {id} in {environment}"),
            Self::SlackRetry(retry) => retry.fmt(out),
            Self::BucketRestore { address, conditions } => write!(out, "{address} {conditions}"),
            Self::RunEvent { event: RunEvent { attempt, address, phase, .. }, .. } => write!(out, "attempt {attempt} {address} {phase}"),
            Self::Change { address, phase } => write!(out, "{address} {phase}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "camelCase", rename_all_fields = "camelCase")]
#[schemars(rename = "Phase")]
pub enum Phase<C = SuggestedCall> {
    Started { request: Uuid, resumed: bool },
    Waiting { needs: Vec<Address>, retry_in: Option<Duration> },
    Submitted { object: Option<String> },
    Completed,
    Failed { failure: Failure<(), C> },
    Withheld { needs: BTreeSet<Address> },
}

impl<C> Phase<C> {
    pub(crate) fn map_next<D>(self, map: impl FnOnce(C) -> D) -> Phase<D> {
        match self {
            Self::Started { request, resumed } => Phase::Started { request, resumed },
            Self::Waiting { needs, retry_in } => Phase::Waiting { needs, retry_in },
            Self::Submitted { object } => Phase::Submitted { object },
            Self::Completed => Phase::Completed,
            Self::Failed { failure } => Phase::Failed { failure: failure.map_next(map) },
            Self::Withheld { needs } => Phase::Withheld { needs },
        }
    }
}

impl<C> fmt::Display for Phase<C> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Started { resumed: true, .. } => out.write_str("resumed"),
            Self::Started { resumed: false, .. } => out.write_str("started"),
            Self::Waiting { needs, retry_in } => {
                match needs.as_slice() {
                    [] => out.write_str("waits for the operation"),
                    needs => write!(out, "waits for {}", needs.iter().format(", ")),
                }?;
                match retry_in {
                    Some(wait) => write!(out, ", retries in {}s", wait.as_secs_f64()),
                    None => Ok(()),
                }
            }
            Self::Submitted { object: Some(object) } => write!(out, "ordered as {object}"),
            Self::Submitted { object: None } => out.write_str("ordered"),
            Self::Completed => out.write_str("completed"),
            Self::Failed { failure } => write!(out, "failed: {}", failure.message),
            Self::Withheld { needs } if !needs.is_empty() => write!(out, "withheld until {}", needs.iter().format(", ")),
            Self::Withheld { .. } => out.write_str("withheld"),
        }
    }
}
