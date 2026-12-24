use core::num::NonZero;
use core::str::FromStr;
use std::path::PathBuf;

use async_trait::async_trait;
use clap::ValueHint;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_with::DeserializeFromStr;
use uuid::Uuid;
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana::reference::{Address, Id, Kind, LOCAL};
use zirbana_state::Readers;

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
pub struct Settle {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The open request, as `state inspect` lists it")]
    pub request: Uuid,
    #[arg(long, value_name = "OBJECT", help = "The native ID of the object the request made")]
    pub id: Option<String>,
    #[arg(long, conflicts_with = "id", required_unless_present = "id", help = "Record that the request made nothing, so the next apply orders again")]
    #[serde(default)]
    pub absent: bool,
}

#[async_trait(?Send)]
impl Request for Settle {
    const NAME: &'static str = "state settle";
    const ABOUT: &'static str = "Decide a request with a lost reply after looking at its supplier";
    const EFFECT: Effect = Effect::Change;

    fn environment(&self) -> Option<&Name> { Some(&self.environment) }

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        if self.absent == self.id.is_some() {
            return Err(DeploymentError::Destination { name: self.request.to_string(), reason: "name the object with `id`, or state that it is `absent`".to_owned() });
        }
        defined(lifetime, host, async |run, definition| {
            let decided = Box::pin(inspection::decide(run, definition.document(), host, &self.environment, self.request, self.id.as_deref())).await?;
            reply.send_partial(decided, |decided| decided.pending.is_some().then_some(DeploymentError::Unresolved("state recovery operations")))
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
    #[arg(value_name = "ADDRESS", help = "End the claims on these addresses alone, such as `app:shop`. Defaults to every claim")]
    #[serde(default)]
    pub addresses: Vec<Address>,
}

#[async_trait(?Send)]
impl Request for Unlock {
    const NAME: &'static str = "state unlock";
    const ABOUT: &'static str = "Release the claim on an environment's state after the previous holder has stopped";
    const EFFECT: Effect = Effect::Replace;

    fn environment(&self) -> Option<&Name> { Some(&self.environment) }

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| reply.send(&inspection::unlock(run, definition.document(), host, self.environment, &self.addresses).await?)).await
    }
}

#[derive(Debug, Clone, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = r#"`local` for the files of this computer, or a store in JSON as `state` holds it, such as {"aws.s3":{"bucket":"studio-state"}}"#)]
pub struct StateLocation(pub Option<Store>);

impl FromStr for StateLocation {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let refused = |reason| InvalidValue::new(format!(r#"`{LOCAL}` or a store such as {{"aws.s3":{{"bucket":"studio-state"}}}} ({reason})"#), text);
        if text == LOCAL { Ok(Self(None)) } else { zirbana::decoding::read(text.as_bytes()).map(|store| Self(Some(store))).map_err(refused) }
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Move {
    #[arg(long, value_name = "STORE", help = r#"The new store as the definition's `state` holds it, such as '{"aws.s3":{"bucket":"studio-state"}}', or local"#)]
    pub to: StateLocation,
}

#[async_trait(?Send)]
impl Request for Move {
    const NAME: &'static str = "state move";
    const ABOUT: &'static str = "Move the state of every environment from the declared store to another one and close the old store";
    const EFFECT: Effect = Effect::Replace;

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let (moved, failure) = Box::pin(inspection::transfer(run, definition.document(), host, self.to.0)).await?;
            reply.send_partial(moved, |_| failure)
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Share {
    #[arg(value_name = "FILE", value_hint = ValueHint::FilePath, help = "The age recipients of every reader, one on each line, as `age-keygen -y` prints them")]
    pub readers: PathBuf,
}

#[async_trait(?Send)]
impl Request for Share {
    const NAME: &'static str = "state share";
    const ABOUT: &'static str = "Seal the state of every environment, and the plans saved after it, to the readers in a file";
    const EFFECT: Effect = Effect::Replace;

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let readers = fs_err::tokio::read_to_string(host.root.join(self.readers)).await?.parse::<Readers>()?;
        defined(lifetime, host, async |run, definition| {
            let (shared, failure) = Box::pin(inspection::share(run, definition.document(), host, readers)).await?;
            reply.send_partial(shared, |_| failure)
        })
        .await
    }
}
