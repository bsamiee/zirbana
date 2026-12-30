use schemars::JsonSchema;
use serde::Deserialize;
use zirbana::names::Name;

use super::releases::{Disposition, Review, Selected, keeping_images, reviewed};
use super::{Answered, Operation, Reply, Single, declared, operations, report_variants};
use crate::host::{Host, Run};
use crate::plan::report;
use crate::releases::{Applied, promotion};
use crate::{DeploymentError, RunHandle};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Promote {
    #[arg(help = "The environment that runs the tested releases, such as `staging`")]
    pub from: Name,
    #[arg(help = "The environment that gets them, such as `production`")]
    pub to: Name,
    #[command(flatten)]
    #[serde(flatten)]
    pub selected: Selected,
    #[command(flatten)]
    #[serde(flatten)]
    pub review: Review,
}

impl Operation for Promote {
    type Answer<'answer> = Single<PromotionReport<'answer>>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { from, to, selected, review } = self;
        let mode = review.resolve(host).await?;
        let saved = matches!(mode, Disposition::Save(_)).then_some(&to);
        declared(lifetime, host, Some(&to), async |run, document| {
            keeping_images(run, document, host, saved, async || {
                let plan = Box::pin(promotion::plan(run, document, (&from, &to), &selected.apps.into_iter().collect(), host)).await?;
                let unresolved = plan.is_partial().then_some(DeploymentError::Unresolved("promotion observations"));
                let mode = match mode {
                    Disposition::Save(_) | Disposition::Apply if unresolved.is_some() => Disposition::Display,
                    Disposition::Save(_) if !plan.is_reviewed() => {
                        let reason = "its network has yet to admit this computer, and the machines behind it are read only then. Promote with `--apply` instead of a saved plan";
                        return Err(DeploymentError::Unsupported { target: to.clone(), reason: reason.to_owned() });
                    }
                    mode => mode,
                };
                Box::pin(reviewed(mode, plan, unresolved, run, document, host, reply)).await
            })
            .await
        })
        .await
    }
}

report_variants!(PromotionReport {
    Receipt(RunHandle),
    Plan(promotion::Promotion),
    Applied(Applied),
    PartialPlan(report::Plan),
} Recorded);

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    promote: Change Promote, "Plan the releases one environment tested for another one, with the same images, or apply them";
}
