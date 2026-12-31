use core::error::Error;
use std::error::Report;

use zirbana_provisioning::procedure::{self, Undo, Withdrawal};

use super::{Cause, Rollout};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Rollout {
    pub fn undo_step<E: Error>(self, cause: procedure::Cause<'_, E>) -> Undo<Self> {
        let cause = match cause {
            procedure::Cause::Withdrawn(Withdrawal::Superseded) => return Undo::Nothing,
            procedure::Cause::Withdrawn(Withdrawal::Requested(reason)) => Cause::Requested(reason.clone()),
            procedure::Cause::Failed(failure) => Cause::Failed(Report::new(failure).to_string()),
        };
        self.undo(cause).map_or(Undo::Irreversible, Undo::Stage)
    }
}
