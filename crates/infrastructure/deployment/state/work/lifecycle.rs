use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_accounts::ObjectReference;
use zirbana_maintenance::Maintenance;
use zirbana_service_manager::ServiceId;

use super::machines::MachineOrder;
use super::{Rewrite, Staged};
use crate::state::availability::Confirmation;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ADDITIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum MachineAddition {
    Capacity,
    Build { run: Uuid },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, strum::IntoStaticStr)]
#[serde(rename_all = "camelCase")]
#[strum(serialize_all = "camelCase", const_into_str)]
pub enum AdditionStage {
    Ordering,
    Placing,
    Removing { reason: String },
}

impl Staged for AdditionStage {
    fn stage(&self) -> &'static str { self.into_str() }

    fn exclusion(&self, _: &Name) -> Option<String> { None }
}

// --- [CHANGES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum MachineChange {
    Drain { off: bool },
    Replacement,
    Resize,
    Retirement,
    Update,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Successor {
    pub order: MachineOrder,
    pub object: ObjectReference,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, strum::IntoStaticStr)]
#[serde(rename_all = "camelCase")]
#[strum(serialize_all = "camelCase", const_into_str)]
pub enum ChangeStage {
    Ordering { drained: bool },
    Starting { successor: Box<Successor>, drained: bool },
    Moving { successor: Box<Successor> },
    Dismissing { successor: Option<Box<Successor>>, reason: String, next: Option<Box<Self>> },
    Draining,
    Drained,
    Updating { maintenance: Box<Maintenance>, running: BTreeSet<ServiceId> },
    Replacing { former: ObjectReference, successor: Box<Successor> },
    Resizing,
    Retiring,
    Returning(Return),
    Returned { checked: Timestamp, down: BTreeMap<Address, String>, running: BTreeSet<ServiceId> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Return {
    pub since: Timestamp,
    pub running: BTreeSet<ServiceId>,
}

impl ChangeStage {
    pub(crate) fn successor(&self) -> Option<&Successor> {
        match self {
            Self::Starting { successor, .. } | Self::Moving { successor } | Self::Replacing { successor, .. } => Some(successor),
            Self::Dismissing { successor, .. } => successor.as_deref(),
            Self::Ordering { .. } | Self::Draining | Self::Drained | Self::Updating { .. } | Self::Resizing | Self::Retiring | Self::Returning(_) | Self::Returned { .. } => None,
        }
    }
}

impl Staged for ChangeStage {
    fn stage(&self) -> &'static str { self.into_str() }

    fn exclusion(&self, _: &Name) -> Option<String> { None }
}

// --- [LOSSES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MachineLoss {
    pub since: Timestamp,
    pub confirmation: Confirmation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abandons: Option<BTreeSet<Address>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resumes: Option<MachineChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, strum::IntoStaticStr)]
#[serde(rename_all = "camelCase")]
#[strum(serialize_all = "camelCase", const_into_str)]
pub enum LossStage {
    Fencing,
    Starting { since: Timestamp },
    Reserving { abandoned: BTreeSet<Address> },
    Replacing { former: ObjectReference },
    Returning { since: Timestamp },
    Returned { checked: Timestamp, down: BTreeMap<Address, String> },
}

impl Staged for LossStage {
    fn stage(&self) -> &'static str { self.into_str() }

    fn exclusion(&self, _: &Name) -> Option<String> { None }
}
