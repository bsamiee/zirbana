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

use super::{choice, operations};
use crate::DeploymentError;
use crate::inspection::{Adoption, Certificates, ClaimRemoval, Decision, History, Inspection, Recovery, Requests, Rewritten};

// --- [TYPES] ---------------------------------------------------------------------------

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

// --- [OPERATIONS] ----------------------------------------------------------------------

choice! {
    Decision {
        Absent {
            #[arg(long)]
            #[arg(help = "Close a request that made nothing, so the next apply orders again. Its supplier or machine is asked first, and nothing changes where it shows the object or cannot be asked")]
            absent: bool,
        } => Self::Absent,
        Object {
            #[arg(long, value_name = "OBJECT", required_unless_present = "absent")]
            #[arg(help = "The native ID of the object the request made. It is recorded once its supplier shows it")]
            id: String,
        } => Self::Id(id),
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    state inspect: Read Inspect(Target::Local) {
        #[arg(help = "The environment, such as production or local")]
        environment: Name,
    } = |context| context.inspect(&environment) => Inspection, "Read stored release identities, claims, assignments and operation receipts";

    state history: Read Revisions(Target::Local) {
        #[arg(help = "The environment, such as production or local")]
        environment: Name,
        #[arg(long, help = "Maximum number of revisions to return")]
        limit: Option<NonZero<usize>>,
    } = |context| context.history(environment, limit) => History, "List retained deployment revisions with the newest first";

    state authority: Read Authority(Target::Local) {
        #[arg(help = "The environment, such as production")]
        environment: Name,
    } = |context| context.authority(&environment) => Certificates, "Print the certificate authority of an environment, for browsers and programs outside it to import";

    state repair: Change Repair(environment) {
        #[arg(long, help = "Limit recovery to this machine, such as machine:web-1, and its assigned operations")]
        machine: Option<Id<{ Kind::Machine }>>,
    } = |operator| operator.settle(machine.map_or(Requests::All, Requests::Machine)) => Recovery: Recovery::into_failures,
        "Settle interrupted operations from their recorded and native evidence";

    state settle: Change Settle(environment) {
        #[arg(help = "The open request, as `state inspect` lists it")]
        request: Uuid,
        #[command(flatten)]
        decision: Decision,
    } = |operator| operator.settle(Requests::One { request, decision }) => Recovery: Recovery::into_failures, "Decide a request with a lost reply after looking at its supplier";

    state adopt: Change Adopt(environment) {
        #[arg(help = "The declared machine to adopt, such as machine:web-1")]
        machine: Id<{ Kind::Machine }>,
    } = |operator| operator.adopt(&machine) => Adoption, "Record the native identity of a declared existing machine";

    state unlock: Replace Unlock(Target::Local) {
        #[arg(help = "The environment, such as production or local. A local one ends the claims of stopped commands itself")]
        environment: Name,
        #[arg(value_name = "ADDRESS", help = "End claims found on the first read that overlap these addresses, such as `app:shop`. Omit for the whole environment")]
        addresses: Vec<Address>,
    } = |context| context.unlock(&environment, &addresses) => ClaimRemoval, "Release the claim on an environment's state after the previous holder has stopped";

    state move: Replace Move(Target::Local) {
        #[arg(long, value_name = "STORE")]
        #[arg(help = r#"The new store in JSON as the definition's `state` holds it, such as {"aws.s3":{"bucket":"studio-state"}}, or `local` for the files of this computer"#)]
        to: Destination,
    } = |context| context.move_state(match to {
        Destination::Local => None,
        Destination::Store(store) => Some(store),
    }) => Rewritten, "Move the state of every environment from the declared store to another one and close the old store";

    state share: Replace Share(Target::Local) {
        #[arg(value_name = "FILE", value_hint = ValueHint::FilePath, help = "The age recipients of every reader, one on each line, as `age-keygen -y` prints them")]
        readers: PathBuf,
    } = |context| async {
        let reading = context.run.bounded(async || fs_err::tokio::read_to_string(context.host.root.join(readers)).await.map_err(DeploymentError::from));
        Box::pin(context.share_state(reading.await?.parse::<Readers>()?)).await
    } => Rewritten, "Seal the state of every environment, and the plans saved after it, to the readers in a file";
}
