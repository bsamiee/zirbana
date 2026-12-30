use core::marker::ConstParamTy;

use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;
use zirbana::reference::LOCAL;

use super::{Answered, Declaration, Operation, Reply, Single, declared, operations};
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
pub struct RunRequest<const ACTION: Action> {
    #[arg(help = "The run identity")]
    pub id: Uuid,
    #[arg(default_value = LOCAL, help = "The run's environment")]
    #[serde(default)]
    pub environment: Target,
    #[arg(long, help = "Include changes after this event number. Follow starts at the beginning by default")]
    pub after: Option<u64>,
}

impl<const ACTION: Action> Operation for RunRequest<ACTION>
where Self: Declaration
{
    type Answer<'answer> = Single<RunReport>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { id, environment, after } = self;
        reply.send(&declared(lifetime, host, environment.name(), async |run, document| runs::operate(run, document, &environment, id, host, ACTION, after).await).await?)
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    run follow: Read RunRequest<{ Action::Follow }>, "Follow a retained operation from its saved position";
    run resume: Run RunRequest<{ Action::Resume }>, "Continue an interrupted operation";
    run cancel: Change RunRequest<{ Action::Cancel }>, "Ask a worker to stop and report its current state";
}
