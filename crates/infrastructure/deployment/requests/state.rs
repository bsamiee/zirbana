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

use super::{Answered, Operation, Reply, Single, declared, operations};
use crate::host::{Host, Run};
use crate::{DeploymentError, inspection};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Inspect {
    #[arg(help = "The environment, such as production or local")]
    pub environment: Name,
}

impl Operation for Inspect {
    type Answer<'answer> = Single<inspection::Inspection>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment } = self;
        reply.send(&declared(lifetime, host, Some(&environment), async |run, document| inspection::inspect(run, document, host, &environment).await).await?)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Revisions {
    #[arg(help = "The environment, such as production or local")]
    pub environment: Name,
    #[arg(long, help = "Maximum number of revisions to return")]
    pub limit: Option<NonZero<usize>>,
}

impl Operation for Revisions {
    type Answer<'answer> = Single<inspection::History>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, limit } = self;
        reply.send(&declared(lifetime, host, Some(&environment), async |run, document| inspection::history(run, document, host, &environment, limit).await).await?)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Authority {
    #[arg(help = "The named environment, such as production")]
    pub environment: Name,
}

impl Operation for Authority {
    type Answer<'answer> = Single<inspection::AuthorityReport>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment } = self;
        reply.send(&declared(lifetime, host, Some(&environment), async |run, document| inspection::authority(run, document, host, &environment).await).await?)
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

impl Operation for Repair {
    type Answer<'answer> = Single<inspection::RepairReport>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, machine } = self;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let repaired = Box::pin(inspection::repair(run, document, host, &environment, machine.as_ref().map(Id::name))).await?;
            reply.send_partial(repaired, |repaired| repaired.is_partial().then_some(DeploymentError::Unresolved("state recovery operations")))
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

impl Operation for Settle {
    type Answer<'answer> = Single<inspection::Decision>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, request, id, absent } = self;
        (absent == id.is_none()).ok_or_else(|| DeploymentError::Destination { name: request.to_string(), reason: "name the object with `id`, or state that it is `absent`".to_owned() })?;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let decided = Box::pin(inspection::decide(run, document, host, &environment, request, id.as_deref())).await?;
            reply.send_partial(decided, |decided| decided.settlement.is_open().then_some(DeploymentError::Unresolved("state recovery operations")))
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

impl Operation for Adopt {
    type Answer<'answer> = Single<inspection::Adoption>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, machine } = self;
        reply.send(&declared(lifetime, host, Some(&environment), async |run, document| Box::pin(inspection::adopt(run, document, host, &environment, machine.name())).await).await?)
    }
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

impl Operation for Unlock {
    type Answer<'answer> = Single<inspection::ClaimRemoval>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, addresses } = self;
        reply.send(&declared(lifetime, host, Some(&environment), async |run, document| inspection::unlock(run, document, host, environment.clone(), &addresses).await).await?)
    }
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

impl Operation for Move {
    type Answer<'answer> = Single<inspection::Rewritten>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let to = match self.to {
            Destination::Local => None,
            Destination::Store(store) => Some(store),
        };
        let (report, failures) = declared(lifetime, host, None, async |run, document| Box::pin(inspection::transfer(run, document, host, to)).await).await?;
        reply.send_partial(report, |_| failures)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Share {
    #[arg(value_name = "FILE", value_hint = ValueHint::FilePath, help = "The age recipients of every reader, one on each line, as `age-keygen -y` prints them")]
    pub readers: PathBuf,
}

impl Operation for Share {
    type Answer<'answer> = Single<inspection::Rewritten>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let readers = lifetime.bounded(async || fs_err::tokio::read_to_string(host.root.join(self.readers)).await.map_err(DeploymentError::from)).await?.parse::<Readers>()?;
        let (report, failures) = declared(lifetime, host, None, async |run, document| Box::pin(inspection::share(run, document, host, readers)).await).await?;
        reply.send_partial(report, |_| failures)
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    state inspect: Read Inspect, "Read stored release identities, claims, assignments and operation receipts";
    state history: Read Revisions, "List retained deployment revisions with the newest first";
    state authority: Read Authority, "Print the certificate authority of an environment, for browsers and programs outside it to import";
    state repair: Change Repair, "Settle interrupted operations from their recorded and native evidence";
    state settle: Change Settle, "Decide a request with a lost reply after looking at its supplier";
    state adopt: Change Adopt, "Record the native identity of a declared existing machine";
    state unlock: Replace Unlock, "Release the claim on an environment's state after the previous holder has stopped";
    state move: Replace Move, "Move the state of every environment from the declared store to another one and close the old store";
    state share: Replace Share, "Seal the state of every environment, and the plans saved after it, to the readers in a file";
}
