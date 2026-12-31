use core::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::names::Name;

use super::{At, Partial, Unary, operations, request};
use crate::releases::delivery::preview::Listed;
use crate::releases::redeployment::Resumed;
use crate::retirement::Applied;
use crate::retirement::report::Outcome;
use crate::{DeploymentError, Operator};

// --- [TYPES] ---------------------------------------------------------------------------

#[request(environment, "The production environment whose previews to list")]
pub struct List {}

#[request(environment, "The production environment whose preview to remove")]
pub struct Remove {
    #[arg(help = "The preview name shown by `preview list`")]
    pub preview: Name,
}

impl Unary for Remove {
    type Answer = Partial<Removed>;

    async fn answer(self, operator: At<'_, Self>) -> Result<Self::Answer, DeploymentError> {
        let Self { environment, preview } = self;
        let removed = operator.remove_preview(&preview).await?;
        let (found, pending) = (removed.is_some(), removed.as_ref().is_some_and(Applied::is_partial));
        let (outcomes, unresolved) = removed.map_or_default(Applied::into_parts);
        Ok(Partial::new(Removed { environment, preview, found, pending, outcomes }, unresolved))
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
    preview list: Read List() = operator.previews() => Listed, "List the environment's preview releases";
    preview remove: Replace Remove, "Remove a named preview and its resources";
    release resume: Change Resume = Operator::resume_delivery => Resumed, "Allow delivery to release again after a rollback";
}
