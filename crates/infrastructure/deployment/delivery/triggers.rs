use core::num::NonZero;
use std::env;

use serde::Deserialize;
use zirbana::decoding::read;

use super::{Action, DeliveryError};
use crate::DeploymentError;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const TOKEN: &str = "GITHUB_TOKEN";

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) enum Trigger {
    Branch,
    Ignored,
    ChangeRequest(NonZero<u64>),
    Drift,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn select(action: Option<Action>, branch: &str) -> Result<Trigger, DeploymentError> {
    match (action, env::var("GITHUB_EVENT_NAME").ok().as_deref()) {
        (Some(Action::Promote), _) | (None, None | Some("workflow_dispatch")) => Ok(Trigger::Branch),
        (Some(Action::Drift), _) | (None, Some("schedule")) => Ok(Trigger::Drift),
        (Some(Action::Preview { number }), _) => Ok(Trigger::ChangeRequest(number)),
        (None, Some(event @ ("pull_request" | "pull_request_target"))) => {
            #[derive(Deserialize)]
            struct Event {
                number: NonZero<u64>,
            }
            let path = env::var_os("GITHUB_EVENT_PATH").ok_or_else(|| DeliveryError::Event(event.to_owned()))?;
            let payload = fs_err::tokio::read(path).await?;
            let Event { number } = read(&payload).map_err(DeliveryError::EventPayload)?;
            Ok(Trigger::ChangeRequest(number))
        }
        (None, Some("push")) => {
            let reference = env::var("GITHUB_REF").map_err(|_| DeliveryError::Event("push".to_owned()))?;
            let production = octocrab::params::repos::Reference::Branch(branch.to_owned());
            Ok(if reference == production.full_ref_url() { Trigger::Branch } else { Trigger::Ignored })
        }
        (None, Some(event)) => Err(DeliveryError::Event(event.to_owned()).into()),
        (Some(Action::Pipeline { .. }), _) => Ok(Trigger::Ignored),
    }
}
