use core::num::NonZero;
use core::str::FromStr;
use std::path::PathBuf;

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

use super::{Reply, declared};
use crate::host::{Host, Run};
use crate::{DeploymentError, inspection};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Inspect {
    #[arg(help = "The named environment")]
    pub environment: Name,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Revisions {
    #[arg(help = "The named environment")]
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
    #[arg(long, value_name = "OBJECT", help = "The native ID of the object the request made")]
    pub id: Option<String>,
    #[arg(long, conflicts_with = "id", required_unless_present = "id", help = "Record that the request made nothing, so the next apply orders again")]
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
    #[arg(help = "Environment whose state is claimed")]
    pub environment: Name,
    #[arg(value_name = "ADDRESS", help = "End the claims on these addresses alone, such as `app:shop`. Defaults to every claim")]
    #[serde(default)]
    pub addresses: Vec<Address>,
}

#[derive(Debug, Clone, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = r#"`local` for the files of this computer, or a store in JSON as `state` holds it, such as {"aws.s3":{"bucket":"studio-state"}}"#)]
pub struct Location(pub Option<Store>);

impl FromStr for Location {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let refused = |reason: serde_path_to_error::Error<serde_json::Error>| {
            InvalidValue::new(format!(r#"`{LOCAL}` or part of a store without its credentials, such as {{"aws.s3":{{"bucket":"studio-state"}}}}"#), reason.path().to_string())
        };
        if text == LOCAL { Ok(Self(None)) } else { zirbana::decoding::read(text.as_bytes()).map(|store| Self(Some(store))).map_err(refused) }
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Move {
    #[arg(long, value_name = "STORE", help = r#"The new store as the definition's `state` holds it, such as '{"aws.s3":{"bucket":"studio-state"}}', or local"#)]
    pub to: Location,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Share {
    #[arg(value_name = "FILE", value_hint = ValueHint::FilePath, help = "The age recipients of every reader, one on each line, as `age-keygen -y` prints them")]
    pub readers: PathBuf,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn inspect(Inspect { environment }: Inspect, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| reply.send(&inspection::inspect(run, document, host, &environment).await?)).await
}

pub(super) async fn history(Revisions { environment, limit }: Revisions, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| reply.send(&inspection::history(run, document, host, &environment, limit).await?)).await
}

pub(super) async fn repair(Repair { environment, machine }: Repair, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| {
        let repaired = Box::pin(inspection::repair(run, document, host, &environment, machine.as_ref().map(Id::name))).await?;
        reply.send_partial(repaired, |repaired| repaired.partial().then_some(DeploymentError::Unresolved("state recovery operations")))
    })
    .await
}

pub(super) async fn settle(Settle { environment, request, id, absent }: Settle, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    (absent == id.is_none()).ok_or_else(|| DeploymentError::Destination { name: request.to_string(), reason: "name the object with `id`, or state that it is `absent`".to_owned() })?;
    declared(lifetime, host, Some(&environment), async |run, document| {
        let decided = Box::pin(inspection::decide(run, document, host, &environment, request, id.as_deref())).await?;
        reply.send_partial(decided, |decided| decided.pending.is_some().then_some(DeploymentError::Unresolved("state recovery operations")))
    })
    .await
}

pub(super) async fn adopt(Adopt { environment, machine }: Adopt, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| reply.send(&Box::pin(inspection::adopt(run, document, host, &environment, machine.name())).await?)).await
}

pub(super) async fn unlock(Unlock { environment, addresses }: Unlock, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| reply.send(&inspection::unlock(run, document, host, environment.clone(), &addresses).await?)).await
}

pub(super) async fn transfer(Move { to }: Move, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    declared(lifetime, host, None, async |run, document| {
        let (moved, failure) = Box::pin(inspection::transfer(run, document, host, to.0)).await?;
        reply.send_partial(moved, |_| failure)
    })
    .await
}

pub(super) async fn share(Share { readers }: Share, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    let readers = fs_err::tokio::read_to_string(host.root.join(readers)).await?.parse::<Readers>()?;
    declared(lifetime, host, None, async |run, document| {
        let (shared, failure) = Box::pin(inspection::share(run, document, host, readers)).await?;
        reply.send_partial(shared, |_| failure)
    })
    .await
}
