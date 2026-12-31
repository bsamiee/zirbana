use zirbana::names::Name;

use super::releases::{Review, Selected};
use super::{Arguments, Partial, operations, request};
use crate::host::boxed;
use crate::releases::redeployment::VersionPlan;
use crate::releases::reviews::Reviewed;

// --- [TYPES] ---------------------------------------------------------------------------

#[request]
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

impl Arguments for Promote {
    type On = (Name, Review);

    fn on(&self) -> (Name, Review) { (self.to.clone(), self.review.clone()) }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    promote: Change Promote(from, selected) = reviewer.answer(boxed(|| reviewer.promotion(&from, selected.apps.into_iter().collect()))) => Partial<Reviewed<VersionPlan>>,
        "Plan the releases one environment tested for another one, with the same images, or apply them";
}
