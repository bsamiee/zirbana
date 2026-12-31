use core::num::NonZero;
use core::str::FromStr;
use std::path::PathBuf;

use clap::ValueHint;
use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana::reference::{Address, Id, Kind, LOCAL};
use zirbana_state::Readers;

use super::{At, Partial, Unary, operations, request};
use crate::DeploymentError;
use crate::inspection::{Adoption, Certificates, ClaimRemoval, History, Inspection, Recovery, Requests, Rewritten};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [READING]

#[request(Target::Local)]
pub struct Inspect {
    #[arg(help = "The environment, such as production or local")]
    pub environment: Name,
}

#[request(Target::Local)]
pub struct Revisions {
    #[arg(help = "The environment, such as production or local")]
    pub environment: Name,
    #[arg(long, help = "Maximum number of revisions to return")]
    pub limit: Option<NonZero<usize>>,
}

#[request(Target::Local)]
pub struct Authority {
    #[arg(help = "The environment, such as production")]
    pub environment: Name,
}

// --- [RECOVERY]

#[request(environment)]
pub struct Repair {
    #[arg(long, help = "Limit recovery to this machine, such as machine:web-1, and its assigned operations")]
    pub machine: Option<Id<{ Kind::Machine }>>,
}

#[request(environment)]
pub struct Settle {
    #[arg(help = "The open request, as `state inspect` lists it")]
    pub request: Uuid,
    #[arg(long, value_name = "OBJECT", help = "The native ID of the object the request made. It is recorded once its supplier shows it")]
    pub id: Option<String>,
    #[arg(
        long,
        conflicts_with = "id",
        required_unless_present = "id",
        help = "Close a request that made nothing, so the next apply orders again. Its supplier or machine is asked first, and nothing changes where it shows the object or cannot be asked"
    )]
    #[serde(default)]
    pub absent: bool,
}

impl Unary for Settle {
    type Answer = Partial<Recovery>;

    async fn answer(self, operator: At<'_, Self>) -> Result<Self::Answer, DeploymentError> {
        let Self { request, id: object, absent, .. } = self;
        (absent == object.is_none()).ok_or_else(|| DeploymentError::Destination { name: request.to_string(), reason: "name the object with `id`, or state that it is `absent`".to_owned() })?;
        Box::pin(operator.settle(Requests::One { request, object })).await.map(Into::into)
    }
}

impl From<Recovery> for Partial<Recovery> {
    fn from(recovery: Recovery) -> Self {
        let unresolved = recovery.is_partial().then_some(DeploymentError::Unresolved("state recovery operations"));
        Self::new(recovery, unresolved)
    }
}

#[request(environment)]
pub struct Adopt {
    #[arg(help = "The declared machine to adopt, such as machine:web-1")]
    pub machine: Id<{ Kind::Machine }>,
}

#[request(Target::Local)]
pub struct Unlock {
    #[arg(help = "The environment, such as production or local. A local one ends the claims of stopped commands itself")]
    pub environment: Name,
    #[arg(value_name = "ADDRESS", help = "End claims found on the first read that overlap these addresses, such as `app:shop`. Omit for the whole environment")]
    #[serde(default)]
    pub addresses: Vec<Address>,
}

// --- [STORES]

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "StateDestination")]
pub enum Destination {
    Local,
    #[serde(untagged)]
    Store(Store),
}

impl FromStr for Destination {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            LOCAL => Ok(Self::Local),
            value =>
                zirbana::decoding::read(value.as_bytes()).map_err(|error| format!("expected `{LOCAL}`, or a store in JSON as the definition's `state` holds it. It is refused at `{}`", error.path())),
        }
    }
}

#[request(Target::Local)]
pub struct Move {
    #[arg(long, value_name = "STORE", help = r#"The new store in JSON as the definition's `state` holds it, such as {"aws.s3":{"bucket":"studio-state"}}, or `local` for the files of this computer"#)]
    pub to: Destination,
}

impl Unary for Move {
    type Answer = Partial<Rewritten>;

    async fn answer(self, context: At<'_, Self>) -> Result<Partial<Rewritten>, DeploymentError> {
        let store = match self.to {
            Destination::Local => None,
            Destination::Store(store) => Some(store),
        };
        Box::pin(context.move_state(store)).await.map(Into::into)
    }
}

#[request(Target::Local)]
pub struct Share {
    #[arg(value_name = "FILE", value_hint = ValueHint::FilePath, help = "The age recipients of every reader, one on each line, as `age-keygen -y` prints them")]
    pub readers: PathBuf,
}

impl Unary for Share {
    type Answer = Partial<Rewritten>;

    async fn answer(self, context: At<'_, Self>) -> Result<Partial<Rewritten>, DeploymentError> {
        let reading = context.run.bounded(async || fs_err::tokio::read_to_string(context.host.root.join(self.readers)).await.map_err(DeploymentError::from));
        let readers = reading.await?.parse::<Readers>()?;
        Box::pin(context.share_state(readers)).await.map(Into::into)
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    state inspect: Read Inspect(environment) = context.inspect(&environment) => Inspection, "Read stored release identities, claims, assignments and operation receipts";
    state history: Read Revisions(environment, limit) = context.history(environment, limit) => History, "List retained deployment revisions with the newest first";
    state authority: Read Authority(environment) = context.authority(&environment) => Certificates, "Print the certificate authority of an environment, for browsers and programs outside it to import";
    state repair: Change Repair(machine) = operator.settle(machine.map_or(Requests::All, Requests::Machine)) => Partial<Recovery>,
        "Settle interrupted operations from their recorded and native evidence";
    state settle: Change Settle, "Decide a request with a lost reply after looking at its supplier";
    state adopt: Change Adopt(machine) = operator.adopt(&machine) => Adoption, "Record the native identity of a declared existing machine";
    state unlock: Replace Unlock(environment, addresses) = context.unlock(&environment, &addresses) => ClaimRemoval,
        "Release the claim on an environment's state after the previous holder has stopped";
    state move: Replace Move, "Move the state of every environment from the declared store to another one and close the old store";
    state share: Replace Share, "Seal the state of every environment, and the plans saved after it, to the readers in a file";
}
