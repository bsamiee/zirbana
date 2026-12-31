use super::{Partial, operations, request};
use crate::plan::drift;
use crate::{DeploymentError, Operator};

// --- [TYPES] ---------------------------------------------------------------------------

impl From<drift::Report> for Partial<drift::Report> {
    fn from(report: drift::Report) -> Self {
        let unresolved = (!report.unread.is_empty()).then_some(DeploymentError::Unresolved("drift observations"));
        Self::new(report, unresolved)
    }
}

#[request(environment)]
pub struct Inventory {
    #[arg(long, help = "List only objects with no matching declaration")]
    #[serde(default)]
    pub undeclared: bool,
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    drift: Read Drift = Operator::drift => Partial<drift::Report>, "Compare declared, recorded and observed resources and report differences";
    inventory: Read Inventory(undeclared) = operator.account_objects(undeclared) => Partial<drift::Inventory>, "List objects visible in the environment's configured accounts";
}
