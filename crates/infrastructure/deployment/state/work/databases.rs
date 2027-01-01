use std::collections::BTreeSet;

use jiff::Timestamp;
use zirbana::overrides::DataOwner;
use zirbana::provider::ProviderName;
use zirbana::reference::Address;
use zirbana_placement::services::{self, DatabaseShare, Delivery};
use zirbana_provisioning::procedure::{Cause, Stage, Undo};
use zirbana_provisioning::record::Request;

use super::{Infrastructure, stored};
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

#[stored(flattened, derive_more::Deref)]
pub struct Share {
    #[deref]
    #[serde(flatten)]
    pub declared: services::Share,
    pub schema: Option<String>,
}

#[stored]
pub struct Message {
    pub name: String,
    pub store: Address,
    pub delivery: Delivery,
}

#[stored(stage)]
pub enum MoveStage {
    Moving,
    GivingUp { reason: String },
}

impl Stage<Infrastructure> for MoveStage {
    fn undo(self, _: &Request<Infrastructure>, cause: Cause<'_, DeploymentError>) -> Undo<Self> {
        match (self, cause) {
            (Self::Moving, Cause::Failed(failure)) if failure.class().is_transient() => Undo::Irreversible,
            (Self::Moving, _) => Undo::Stage(Self::GivingUp { reason: cause.to_string() }),
            (giving_up @ Self::GivingUp { .. }, _) => Undo::Stage(giving_up),
        }
    }
}

#[stored(schemars::JsonSchema)]
pub struct Maintenance {
    #[schemars(with = "String")]
    pub at: Timestamp,
    #[schemars(with = "String")]
    pub due: Timestamp,
    pub unresolved: BTreeSet<String> = BTreeSet::new(),
}

#[stored]
pub struct Endpoint {
    pub address: Option<String> = None,
    pub login: Option<String> = None,
    pub owner: DataOwner,
    pub account: Option<ProviderName> = None,
    pub declared: Option<DatabaseShare> = None,
    pub schema: Option<String> = None,
}
