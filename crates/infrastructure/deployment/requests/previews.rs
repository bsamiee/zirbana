use core::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::names::Name;

use super::{Answered, Operation, Reply, Single, declared, operations};
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::releases::delivery::preview::{self, Summary};
use crate::releases::rollback;
use crate::retirement::Applied;
use crate::retirement::report::Outcome;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct List {
    #[arg(help = "The production environment whose previews to list")]
    pub environment: Name,
}

impl Operation for List {
    type Answer<'answer> = Single<Listed>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment } = self;
        let previews = declared(lifetime, host, Some(&environment), async |run, document| preview::list(run, document, &environment, host).await).await?;
        reply.send(&Listed { environment, previews })
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Remove {
    #[arg(help = "The production environment whose preview to remove")]
    pub environment: Name,
    #[arg(help = "The preview name shown by `preview list`")]
    pub preview: Name,
}

impl Operation for Remove {
    type Answer<'answer> = Single<Removed>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, preview } = self;
        let removed = declared(lifetime, host, Some(&environment), async |run, document| preview::remove(run, document, &environment, &preview, host).await).await?;
        let (found, pending) = (removed.is_some(), removed.as_ref().is_some_and(Applied::is_partial));
        let (outcomes, failures) = removed.map_or_default(|Applied { outcomes, failures }| (outcomes, failures));
        reply.send_partial(Removed { environment, preview, found, pending, outcomes }, |report| Applied { outcomes: report.outcomes, failures }.unresolved())
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Resume {
    #[arg(help = "The environment held at a rollback")]
    pub environment: Name,
}

impl Operation for Resume {
    type Answer<'answer> = Single<rollback::Resumed>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        reply.send(&declared(lifetime, host, Some(&self.environment), async |run, document| rollback::resume(run, document, &self.environment, host).await).await?)
    }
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

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    preview list: Read List, "List the environment's preview releases";
    preview remove: Replace Remove, "Remove a named preview and its resources";
    release resume: Change Resume, "Allow delivery to release again after a rollback";
}
