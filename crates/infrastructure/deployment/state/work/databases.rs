use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::names::Name;
use zirbana::overrides::DataOwner;
use zirbana::provider::ProviderName;
use zirbana::reference::{Address, Origin};
use zirbana::resource::Identity;
use zirbana::resource::postgres::{Extension, Limits, Structure};
use zirbana::values::SettingValue;
use zirbana_placement::services::{BucketPolicy, Delivery, MessageBinding};
use zirbana_provisioning::procedure::{Cause, Undo};

use super::{Rewrite, Staged};
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SHARES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Database {
    pub name: String,
    pub origin: Origin,
    pub extensions: BTreeSet<Extension>,
    pub settings: BTreeMap<String, SettingValue>,
    pub limits: Limits,
    pub structure: Option<Structure>,
    pub schema: Option<String>,
    pub replicas: usize,
    pub messages: BTreeSet<MessageBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Share {
    pub name: String,
    pub origin: Origin,
    pub settings: ShareSettings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum ShareSettings {
    Bucket(BucketPolicy),
    Prefix,
    Identity(Identity),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Message {
    pub name: String,
    pub store: Address,
    pub delivery: Delivery,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, strum::IntoStaticStr)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[strum(serialize_all = "camelCase", const_into_str)]
pub enum MoveStage {
    Moving,
    GivingUp { reason: String },
}

impl MoveStage {
    pub(crate) fn undo(self, cause: Cause<'_, DeploymentError>) -> Undo<Self> {
        match (self, cause) {
            (Self::Moving, Cause::Failed(failure)) if failure.class().is_transient() => Undo::Irreversible,
            (Self::Moving, Cause::Failed(failure)) => Undo::Stage(Self::GivingUp { reason: Report::new(failure).to_string() }),
            (Self::Moving, Cause::Withdrawn(withdrawal)) => Undo::Stage(Self::GivingUp { reason: withdrawal.to_string() }),
            (giving_up @ Self::GivingUp { .. }, _) => Undo::Stage(giving_up),
        }
    }
}

impl Staged for MoveStage {
    fn stage(&self) -> &'static str { self.into_str() }

    fn exclusion(&self, _: &Name) -> Option<String> { None }
}

// --- [MAINTENANCE]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Maintenance {
    #[schemars(with = "String")]
    pub at: Timestamp,
    #[schemars(with = "String")]
    pub due: Timestamp,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unresolved: BTreeSet<String>,
}

// --- [ENDPOINTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Endpoint {
    pub connection: Option<EndpointConnection>,
    pub owner: DataOwner,
    pub account: Option<ProviderName>,
    pub declared: Option<DeclaredDatabase>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredDatabase {
    pub extensions: BTreeSet<Extension>,
    pub settings: BTreeMap<String, SettingValue>,
    pub structure: Option<Structure>,
    pub schema: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EndpointConnection {
    pub endpoint: String,
    pub login: Option<String>,
}
