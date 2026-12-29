use core::marker::ConstParamTy;

use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;
use zirbana::reference::LOCAL;

use super::declared;
use crate::DeploymentError;
use crate::definition::target::Target;
use crate::host::{Host, Run};
use crate::releases::runs::{self, RunReport};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, ConstParamTy, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Action {
    Follow,
    Resume,
    Cancel,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Operation<const ACTION: Action> {
    #[arg(help = "The run identity")]
    pub id: Uuid,
    #[arg(default_value = LOCAL, help = "The run's environment")]
    #[serde(default)]
    pub environment: Target,
    #[arg(long, help = "Include changes after this event number. Follow starts at the beginning by default")]
    pub after: Option<u64>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn operate<const ACTION: Action>(Operation { id, environment, after }: Operation<ACTION>, lifetime: &Run, host: &Host) -> Result<RunReport, DeploymentError> {
    declared(lifetime, host, environment.name(), async |run, document| runs::operate(run, document, &environment, id, host, ACTION, after).await).await
}
