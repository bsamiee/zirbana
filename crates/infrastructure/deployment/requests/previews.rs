use core::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::names::Name;

use super::{Reply, declared};
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::releases::delivery::preview::{self, Summary};
use crate::retirement::Applied;
use crate::retirement::report::Outcome;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct List {
    #[arg(help = "The production environment whose previews to list")]
    pub environment: Name,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Remove {
    #[arg(help = "The production environment whose preview to remove")]
    pub environment: Name,
    #[arg(help = "The preview name shown by `preview list`")]
    pub preview: Name,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Resume {
    #[arg(help = "The environment held at a rollback")]
    pub environment: Name,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Listed {
    pub environment: Name,
    pub previews: Vec<Summary>,
}

impl fmt::Display for Listed {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.previews.as_slice() {
            [] => writeln!(out, "{} has no previews", self.environment),
            previews => previews.iter().try_for_each(|preview| write!(out, "{preview}")),
        }
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Removed {
    pub environment: Name,
    pub preview: Name,
    pub found: bool,
    pub pending: bool,
    pub outcomes: Vec<Outcome>,
}

impl fmt::Display for Removed {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match (self.found, self.pending) {
            (false, _) => "is absent",
            (true, true) => "partly removed",
            (true, false) => "removed",
        };
        writeln!(out, "{} of {} {state}", self.preview, self.environment)?;
        self.outcomes.iter().try_for_each(|outcome| writeln!(out, "  {outcome}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn list(List { environment }: List, lifetime: &Run, host: &Host) -> Result<Listed, DeploymentError> {
    let previews = declared(lifetime, host, Some(&environment), async |run, document| preview::list(run, document, &environment, host).await).await?;
    Ok(Listed { environment, previews })
}

pub(super) async fn remove(Remove { environment, preview }: Remove, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Remove>) -> Result<(), DeploymentError> {
    let removed = declared(lifetime, host, Some(&environment), async |run, document| preview::remove(run, document, &environment, &preview, host).await).await?;
    let (found, pending) = (removed.is_some(), removed.as_ref().is_some_and(Applied::is_partial));
    let (outcomes, failures) = removed.map_or_default(|Applied { outcomes, failures }| (outcomes, failures));
    reply.send_partial(Removed { environment, preview, found, pending, outcomes }, |report| Applied { outcomes: report.outcomes, failures }.unresolved())
}

pub(super) async fn resume(Resume { environment }: Resume, lifetime: &Run, host: &Host) -> Result<crate::releases::rollback::Resumed, DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| crate::releases::rollback::resume(run, document, &environment, host).await).await
}
