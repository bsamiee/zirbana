use serde::{Deserialize, Serialize};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_postgres::replication::{Election, LastPosition};

use super::{Rewrite, Staged};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Takeover {
    pub former: Id<{ Kind::Machine }>,
    pub cause: Cause,
    pub max_lag: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum Cause {
    MachineLoss,
    Failure,
    Switchover { to: Option<Id<{ Kind::Machine }>> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, strum::IntoStaticStr)]
#[serde(rename_all = "camelCase")]
#[strum(serialize_all = "camelCase", const_into_str)]
pub enum TakeoverStage {
    Fencing,
    Electing { last: Option<LastPosition> },
    Promoting { election: Box<Election>, last: Option<LastPosition> },
    Settling,
    Returning { reason: String },
}

impl Staged for TakeoverStage {
    fn stage(&self) -> &'static str { self.into_str() }

    fn exclusion(&self, _: &Name) -> Option<String> { None }
}
