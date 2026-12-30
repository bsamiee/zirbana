use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Cause, Next, Undo, Withdrawal};

use super::{Lifecycle, waiting};
use crate::DeploymentError;
use crate::releases::converge;
use crate::services::hosted;
use crate::state::availability::Vacancy;
use crate::state::work::Infrastructure;
use crate::state::work::lifecycle::{AdditionStage, MachineAddition};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Lifecycle<'_> {
    pub(super) async fn add(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, addition: &MachineAddition) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let adding = async |step: &mut Step<'_, Infrastructure, DeploymentError>, stage| match stage {
            AdditionStage::Ordering => {
                self.order().await?;
                Ok(match (hosted::readmit(self.run, self.operator, self.claim, self.machine).await?, addition) {
                    (Vacancy::Waiting { reason }, _) => waiting(AdditionStage::Ordering, reason),
                    (Vacancy::Ready, MachineAddition::Capacity) => Next::Stage(AdditionStage::Placing),
                    (Vacancy::Ready, MachineAddition::Build { .. }) => Next::Complete(Outputs::default()),
                })
            }
            AdditionStage::Placing => Ok(match converge(self.run, self.operator, self.machine).await? {
                Vacancy::Waiting { reason } => waiting(AdditionStage::Placing, reason),
                Vacancy::Ready => Next::Complete(Outputs::default()),
            }),
            AdditionStage::Removing { reason } => Ok(match self.remove(step).await? {
                Vacancy::Waiting { reason: awaited } => waiting(AdditionStage::Removing { reason }, awaited),
                Vacancy::Ready => Next::Undone { reason },
            }),
        };
        step.proceed(AdditionStage::Ordering, adding, undo).await
    }
}

pub(super) fn undo(stage: AdditionStage, cause: Cause<'_, DeploymentError>) -> Undo<AdditionStage> {
    match (stage, cause) {
        (AdditionStage::Ordering, Cause::Withdrawn(Withdrawal::Requested(reason))) => Undo::Stage(AdditionStage::Removing { reason: reason.clone() }),
        (AdditionStage::Placing, Cause::Withdrawn(Withdrawal::Superseded)) => Undo::Nothing,
        (AdditionStage::Ordering | AdditionStage::Placing | AdditionStage::Removing { .. }, _) => Undo::Irreversible,
    }
}
