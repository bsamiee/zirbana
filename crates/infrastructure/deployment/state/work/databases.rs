use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use zirbana::overrides::DataOwner;
use zirbana::provider::ProviderName;
use zirbana::reference::Address;
use zirbana::resource::postgres::{Extension, Structure};
use zirbana::values::SettingValue;
use zirbana_placement::services::{self, Delivery};
use zirbana_provisioning::procedure::{Cause, Undo};

use super::stored;
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SHARES]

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

impl MoveStage {
    pub(crate) fn undo(self, cause: Cause<'_, DeploymentError>) -> Undo<Self> {
        match (self, cause) {
            (Self::Moving, Cause::Failed(failure)) if failure.class().is_transient() => Undo::Irreversible,
            (Self::Moving, _) => Undo::Stage(Self::GivingUp { reason: cause.to_string() }),
            (giving_up @ Self::GivingUp { .. }, _) => Undo::Stage(giving_up),
        }
    }
}

// --- [MAINTENANCE]

#[stored(schemars::JsonSchema)]
pub struct Maintenance {
    #[schemars(with = "String")]
    pub at: Timestamp,
    #[schemars(with = "String")]
    pub due: Timestamp,
    pub unresolved: BTreeSet<String> = BTreeSet::new(),
}

// --- [ENDPOINTS]

#[stored]
pub struct Endpoint {
    pub connection: Option<EndpointConnection> = None,
    pub owner: DataOwner,
    pub account: Option<ProviderName> = None,
    pub declared: Option<DeclaredDatabase> = None,
}

#[stored]
pub struct DeclaredDatabase {
    pub extensions: BTreeSet<Extension> = BTreeSet::new(),
    pub settings: BTreeMap<String, SettingValue> = BTreeMap::new(),
    pub structure: Option<Structure> = None,
    pub schema: Option<String> = None,
}

#[stored]
pub struct EndpointConnection {
    pub endpoint: String,
    pub login: Option<String> = None,
}
