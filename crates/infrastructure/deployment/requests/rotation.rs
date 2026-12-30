use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::Address;

use super::{Answered, Operation, Reply, Single, declared, operations, report_variants};
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::{Host, Run};
use crate::state::work::rotation::Direction;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Rotate {
    #[arg(help = "The named environment")]
    pub environment: Name,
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

impl Operation for Rotate {
    type Answer<'answer> = Single<RotateReport<'answer>>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, addresses, id, apply, interrupt, withdraw } = self;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let requested = Requested { addresses: addresses.into_iter().collect(), id, interrupt, withdraw };
            if !apply {
                let plan = Box::pin(crate::rotation::plan(run, document, host, &environment, requested)).await?;
                let sent = reply.send(&RotateReport::Plan(&plan));
                return Answered::with(sent, plan.failures());
            }
            let (rotation, failure) = Box::pin(crate::rotation::rotate(run, document, host, &environment, requested)).await?;
            let sent = reply.send(&RotateReport::Rotated(&rotation));
            let unsupported = rotation.unsupported.iter().filter(|_| rotation.phase.direction() == Direction::Forward).map(|(address, reason)| refused(address, reason.as_str()));
            Answered::with(sent, failure.into_iter().chain(unsupported))
        })
        .await
    }
}

report_variants!(RotateReport { Plan(Plan), Rotated(Rotated) });

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    rotate: Change Rotate, "Show which programs new credentials replace, or issue them and retire the former ones";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::rotation::{Plan, Requested, Rotated};
