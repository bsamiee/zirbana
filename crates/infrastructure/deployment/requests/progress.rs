use core::{fmt, time::Duration};
use std::collections::BTreeSet;

use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::{names::Name, reference::Address};

use super::Failure;
use crate::runs::RunEvent;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Progress {
    Session {
        #[schemars(with = "crate::development::Session")]
        value: serde_json::Value,
    },
    Run {
        environment: Name,
        id: Uuid,
    },
    RunEvent {
        environment: Name,
        id: Uuid,
        #[serde(flatten)]
        event: RunEvent,
    },
    Change {
        address: Address,
        phase: Phase,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Phase {
    Started { request: Uuid, resumed: bool },
    Waiting { needs: Vec<Address>, retry_in: Option<Duration> },
    Submitted { object: Option<String> },
    Completed,
    Failed { failure: Failure<()> },
    Withheld { needs: BTreeSet<Address> },
}

impl fmt::Display for Progress {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session { .. } => out.write_str("local session updated"),
            Self::Run { environment, id } => write!(out, "run {id} in {environment}"),
            Self::RunEvent { event: RunEvent { attempt, address, phase, .. }, .. } => write!(out, "attempt {attempt} {address} {phase}"),
            Self::Change { address, phase } => write!(out, "{address} {phase}"),
        }
    }
}

impl fmt::Display for Phase {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Started { resumed: true, .. } => out.write_str("resumed"),
            Self::Started { resumed: false, .. } => out.write_str("started"),
            Self::Waiting { retry_in: Some(wait), .. } => write!(out, "waits {}s before retrying", wait.as_secs_f64()),
            Self::Waiting { needs, .. } if !needs.is_empty() => write!(out, "waits for {}", needs.iter().format(", ")),
            Self::Waiting { .. } => out.write_str("waits for the operation"),
            Self::Submitted { object: Some(object) } => write!(out, "ordered as {object}"),
            Self::Submitted { object: None } => out.write_str("ordered"),
            Self::Completed => out.write_str("completed"),
            Self::Failed { failure } => write!(out, "failed: {}", failure.message),
            Self::Withheld { needs } if !needs.is_empty() => write!(out, "withheld until {}", needs.iter().format(", ")),
            Self::Withheld { .. } => out.write_str("withheld"),
        }
    }
}
