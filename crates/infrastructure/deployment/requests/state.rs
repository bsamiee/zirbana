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

use super::declared;
use crate::host::{Host, Run};
use crate::{DeploymentError, inspection};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Inspect {
    #[arg(help = "The environment, such as production or local")]
    pub environment: Name,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Revisions {
    #[arg(help = "The environment, such as production or local")]
    pub environment: Name,
    #[arg(long, help = "Maximum number of revisions to return")]
    pub limit: Option<NonZero<usize>>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Repair {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(long, help = "Limit recovery to this machine, such as machine:web-1, and its assigned operations")]
    pub machine: Option<Id<{ Kind::Machine }>>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Settle {
    #[arg(help = "The named environment")]
    pub environment: Name,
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

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Adopt {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The declared machine to adopt, such as machine:web-1")]
    pub machine: Id<{ Kind::Machine }>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Unlock {
    #[arg(help = "The environment, such as production or local. A local one ends the claims of stopped commands itself")]
    pub environment: Name,
    #[arg(value_name = "ADDRESS", help = "End claims found on the first read that overlap these addresses, such as `app:shop`. Omit for the whole environment")]
    #[serde(default)]
    pub addresses: Vec<Address>,
}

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

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Move {
    #[arg(long, value_name = "STORE", help = r#"The new store in JSON as the definition's `state` holds it, such as {"aws.s3":{"bucket":"studio-state"}}, or `local` for the files of this computer"#)]
    pub to: Destination,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Share {
    #[arg(value_name = "FILE", value_hint = ValueHint::FilePath, help = "The age recipients of every reader, one on each line, as `age-keygen -y` prints them")]
    pub readers: PathBuf,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn inspect(Inspect { environment }: Inspect, lifetime: &Run, host: &Host) -> Result<inspection::Inspection, DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| inspection::inspect(run, document, host, &environment).await).await
}

pub(super) async fn history(Revisions { environment, limit }: Revisions, lifetime: &Run, host: &Host) -> Result<inspection::History, DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| inspection::history(run, document, host, &environment, limit).await).await
}

pub(super) async fn repair(Repair { environment, machine }: Repair, lifetime: &Run, host: &Host) -> Result<(inspection::RepairReport, Option<DeploymentError>), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| {
        let repaired = Box::pin(inspection::repair(run, document, host, &environment, machine.as_ref().map(Id::name))).await?;
        let failure = repaired.is_partial().then_some(DeploymentError::Unresolved("state recovery operations"));
        Ok((repaired, failure))
    })
    .await
}

pub(super) async fn settle(Settle { environment, request, id, absent }: Settle, lifetime: &Run, host: &Host) -> Result<(inspection::Decision, Option<DeploymentError>), DeploymentError> {
    (absent == id.is_none()).ok_or_else(|| DeploymentError::Destination { name: request.to_string(), reason: "name the object with `id`, or state that it is `absent`".to_owned() })?;
    declared(lifetime, host, Some(&environment), async |run, document| {
        let decided = Box::pin(inspection::decide(run, document, host, &environment, request, id.as_deref())).await?;
        let failure = decided.pending.is_some().then_some(DeploymentError::Unresolved("state recovery operations"));
        Ok((decided, failure))
    })
    .await
}

pub(super) async fn adopt(Adopt { environment, machine }: Adopt, lifetime: &Run, host: &Host) -> Result<inspection::Adoption, DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| Box::pin(inspection::adopt(run, document, host, &environment, machine.name())).await).await
}

pub(super) async fn unlock(Unlock { environment, addresses }: Unlock, lifetime: &Run, host: &Host) -> Result<inspection::ClaimRemoval, DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| inspection::unlock(run, document, host, environment.clone(), &addresses).await).await
}

pub(super) async fn transfer(Move { to }: Move, lifetime: &Run, host: &Host) -> Result<(inspection::Rewritten, Option<DeploymentError>), DeploymentError> {
    let to = match to {
        Destination::Local => None,
        Destination::Store(store) => Some(store),
    };
    declared(lifetime, host, None, async |run, document| Box::pin(inspection::transfer(run, document, host, to)).await).await
}

pub(super) async fn share(Share { readers }: Share, lifetime: &Run, host: &Host) -> Result<(inspection::Rewritten, Option<DeploymentError>), DeploymentError> {
    let readers = lifetime.bounded(async || fs_err::tokio::read_to_string(host.root.join(readers)).await.map_err(DeploymentError::from)).await?.parse::<Readers>()?;
    declared(lifetime, host, None, async |run, document| Box::pin(inspection::share(run, document, host, readers)).await).await
}
