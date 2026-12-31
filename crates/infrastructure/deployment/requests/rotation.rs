use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::reference::Address;

use super::{At, Partial, Unary, operations, request};
use crate::DeploymentError;
use crate::rotation::{Plan, Requested, Rotated};

// --- [TYPES] ---------------------------------------------------------------------------

#[request(environment)]
pub struct Rotate {
    #[arg(value_name = "ADDRESS", help = "The installed services, apps or machines to rotate. Defaults to every supported credential")]
    #[serde(default)]
    pub addresses: Vec<Address>,
    #[arg(long, help = "Resume or retrieve the recorded rotation by ID")]
    pub id: Option<Uuid>,
    #[arg(long, help = "Carry the plan out")]
    #[serde(default)]
    pub apply: bool,
    #[arg(long, help = "Let the programs that the plan names stop while they get their new login")]
    #[serde(default)]
    pub interrupt: bool,
    #[arg(long, conflicts_with = "addresses", help = "Return to the former logins and end the new ones, for as long as no former login has ended")]
    #[serde(default)]
    pub withdraw: bool,
}

impl Unary for Rotate {
    type Answer = Partial<RotateReport>;

    async fn answer(self, operator: At<'_, Self>) -> Result<Partial<RotateReport>, DeploymentError> {
        let Self { addresses, id, apply, interrupt, withdraw, .. } = self;
        let requested = Requested { addresses: addresses.into_iter().collect(), id, interrupt, withdraw };
        if !apply {
            let plan = Box::pin(operator.rotation(requested)).await?;
            let failures = plan.failures().collect::<Vec<_>>();
            return Ok(Partial::new(plan.into(), failures));
        }
        let (rotated, failure) = Box::pin(operator.rotate(requested)).await?;
        let failures = failure.into_iter().chain(rotated.failures()).collect::<Vec<_>>();
        Ok(Partial::new(rotated.into(), failures))
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display, derive_more::From)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum RotateReport {
    Plan(Plan),
    Rotated(Rotated),
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    rotate: Change Rotate, "Show which programs new credentials replace, or issue them and retire the former ones";
}
