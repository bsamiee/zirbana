use core::error::Error;
use std::error::Report;

use zirbana_provisioning::procedure;
use zirbana_provisioning::procedure::{Undo, Until, Withdrawal};

use super::{Cause, Next, Rollout};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl From<Next> for procedure::Next<Rollout, ()> {
    fn from(next: Next) -> Self {
        match next {
            Next::Stage(stage) => Self::Stage(stage),
            Next::Wait { stage, after } => Self::Wait { reason: stage.to_string(), stage, until: after.map_or(Until::Action, Until::After) },
            Next::Complete => Self::Complete(()),
            Next::Undone(cause) => Self::Undone { reason: cause.to_string() },
        }
    }
}

impl Rollout {
    #[must_use]
    pub fn undo_step<E: Error>(self, cause: procedure::Cause<'_, E>) -> Undo<Self> {
        let cause = match cause {
            procedure::Cause::Withdrawn(Withdrawal::Superseded) => return Undo::Nothing,
            procedure::Cause::Withdrawn(Withdrawal::Requested(reason)) => Cause::Requested(reason.clone()),
            procedure::Cause::Failed(failure) => Cause::Failed(Report::new(failure).to_string()),
        };
        self.undo(cause).map_or(Undo::Irreversible, Undo::Stage)
    }
}
