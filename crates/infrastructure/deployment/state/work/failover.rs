use zirbana::reference::{Id, Kind};
use zirbana_postgres::replication::{Election, LastPosition};
use zirbana_provisioning::procedure::Stage;

use super::{Infrastructure, stored};

// --- [TYPES] ---------------------------------------------------------------------------

#[stored]
pub struct Takeover {
    pub former: Id<{ Kind::Machine }>,
    pub cause: Cause,
    pub max_lag: u64,
}

#[stored]
pub enum Cause {
    MachineLoss,
    Failure,
    Switchover { to: Option<Id<{ Kind::Machine }>> },
}

#[stored(stage)]
pub enum TakeoverStage {
    Fencing,
    Electing { last: LastPosition },
    Promoting { election: Box<Election>, last: LastPosition },
    Settling,
    Returning { reason: String },
}

impl Stage<Infrastructure> for TakeoverStage {}

// --- [OPERATIONS] ----------------------------------------------------------------------

zirbana::Rewrite! { Infrastructure: Election, LastPosition }
