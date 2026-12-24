use core::num::NonZero;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};

use super::{Effect, Reply, Request, defined};
use crate::host::{Host, Run};
use crate::{DeploymentError, inspection};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Inspect {
    #[arg(help = "The named environment")]
    pub environment: Name,
}

#[async_trait(?Send)]
impl Request for Inspect {
    const NAME: &'static str = "state inspect";
    const ABOUT: &'static str = "Read stored release identities, claims, assignments and operation receipts";
    const EFFECT: Effect = Effect::Read;

    fn environment(&self) -> Option<&Name> { Some(&self.environment) }

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| reply.send(&inspection::inspect(run, definition.document(), host, &self.environment).await?)).await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Revisions {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(long, help = "Maximum number of revisions to return")]
    pub limit: Option<NonZero<usize>>,
}

#[async_trait(?Send)]
impl Request for Revisions {
    const NAME: &'static str = "state history";
    const ABOUT: &'static str = "List retained deployment revisions with the newest first";
    const EFFECT: Effect = Effect::Read;

    fn environment(&self) -> Option<&Name> { Some(&self.environment) }

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| reply.send(&inspection::history(run, definition.document(), host, &self.environment, self.limit).await?)).await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Repair {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(long, help = "Limit recovery to this machine, such as machine:web-1, and its assigned operations")]
    pub machine: Option<Id<{ Kind::Machine }>>,
}

#[async_trait(?Send)]
impl Request for Repair {
    const NAME: &'static str = "state repair";
    const ABOUT: &'static str = "Settle interrupted operations from their recorded and native evidence";
    const EFFECT: Effect = Effect::Change;

    fn environment(&self) -> Option<&Name> { Some(&self.environment) }

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let repaired = Box::pin(inspection::repair(run, definition.document(), host, &self.environment, self.machine.as_ref().map(Id::name))).await?;
            reply.send_partial(repaired, |repaired| repaired.partial().then_some(DeploymentError::Unresolved("state recovery operations")))
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Adopt {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The declared machine to adopt, such as machine:web-1")]
    pub machine: Id<{ Kind::Machine }>,
}

#[async_trait(?Send)]
impl Request for Adopt {
    const NAME: &'static str = "state adopt";
    const ABOUT: &'static str = "Record the native identity of a declared existing machine";
    const EFFECT: Effect = Effect::Change;

    fn environment(&self) -> Option<&Name> { Some(&self.environment) }

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| reply.send(&Box::pin(inspection::adopt(run, definition.document(), host, &self.environment, self.machine.name())).await?)).await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Unlock {
    #[arg(help = "Environment whose state is claimed")]
    pub environment: Name,
}

#[async_trait(?Send)]
impl Request for Unlock {
    const NAME: &'static str = "state unlock";
    const ABOUT: &'static str = "Release the claim on an environment's state after the previous holder has stopped";
    const EFFECT: Effect = Effect::Replace;

    fn environment(&self) -> Option<&Name> { Some(&self.environment) }

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| reply.send(&inspection::unlock(run, definition.document(), host, self.environment).await?)).await
    }
}
