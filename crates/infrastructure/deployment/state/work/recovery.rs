use core::error::Error;
use std::collections::BTreeSet;

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, RecordedName};
use zirbana_postgres::docker::{Ready, Recovered, RecoveredLogins, RecoveryEnd, Serving, Successor, SuccessorStage};
use zirbana_provisioning::procedure::{Cause, Undo};

use super::continuity::{Pause, reason};
use super::{Rewrite, Staged};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerReturn {
    pub id: Uuid,
    pub backend: RecordedName,
    pub environment: RecordedName,
    pub instance: RecordedName,
    pub machine: Id<{ Kind::Machine }>,
    pub owners: BTreeSet<Address>,
    #[schemars(with = "serde_json::Value")]
    pub successor: Successor,
    #[schemars(with = "String")]
    pub keep_until: Timestamp,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unsent: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, strum::IntoStaticStr)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[strum(serialize_all = "camelCase", const_into_str)]
pub enum ReturnStage {
    Staging,
    Pausing { pause: Pause, recovered: Successor<Recovered> },
    Sealing { pause: Pause, recovered: Successor<Recovered> },
    Installing { pause: Pause, ready: Successor<Ready> },
    Resuming { pause: Pause, server: RecoveredServer },
    Archiving { serving: Successor<Serving> },
    Ending { server: RecoveredServer },
    Undoing { pause: Option<Pause>, reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecoveredServer {
    pub successor: SuccessorStage,
}

impl RecoveredServer {
    pub(crate) const fn end(&self) -> Option<RecoveryEnd> {
        match &self.successor {
            SuccessorStage::Planned(_) => None,
            SuccessorStage::Recovered(successor) => Some(successor.stage.end),
            SuccessorStage::Ready(successor) => Some(successor.stage.end),
            SuccessorStage::Serving(successor) => Some(successor.stage.end),
        }
    }

    pub(crate) const fn logins(&self) -> Option<&RecoveredLogins> {
        match &self.successor {
            SuccessorStage::Planned(_) | SuccessorStage::Recovered(_) => None,
            SuccessorStage::Ready(successor) => Some(&successor.stage.logins),
            SuccessorStage::Serving(successor) => Some(&successor.stage.logins),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ReturnStage {
    pub(crate) const fn has_paused(&self) -> bool { !matches!(self, Self::Staging | Self::Archiving { .. } | Self::Ending { .. } | Self::Undoing { pause: None, .. }) }

    pub(crate) const fn finishes_alone(&self) -> bool { !matches!(self, Self::Staging | Self::Pausing { .. } | Self::Sealing { .. }) }

    pub(crate) fn undo<E: Error>(self, cause: Cause<'_, E>) -> Undo<Self> {
        match (self, &cause) {
            (Self::Staging, _) => Undo::Stage(Self::Undoing { pause: None, reason: reason(&cause) }),
            (Self::Pausing { pause, .. } | Self::Sealing { pause, .. }, _) => Undo::Stage(Self::Undoing { pause: Some(pause), reason: reason(&cause) }),
            (Self::Resuming { server, .. } | Self::Ending { server }, Cause::Withdrawn(_)) => Undo::Stage(Self::Ending { server }),
            (Self::Archiving { serving }, Cause::Withdrawn(_)) => Undo::Stage(Self::Ending { server: RecoveredServer { successor: SuccessorStage::Serving(serving) } }),
            (Self::Undoing { pause: Some(_), reason }, Cause::Withdrawn(_)) => Undo::Stage(Self::Undoing { pause: None, reason }),
            (Self::Undoing { pause: None, .. }, Cause::Withdrawn(_)) => Undo::Nothing,
            (Self::Installing { .. }, _) | (Self::Resuming { .. } | Self::Archiving { .. } | Self::Ending { .. } | Self::Undoing { .. }, Cause::Failed(_)) => Undo::Irreversible,
        }
    }
}

impl Staged for ReturnStage {
    fn stage(&self) -> &'static str { self.into_str() }

    fn exclusion(&self, environment: &Name) -> Option<String> {
        let ending =
            if self.finishes_alone() { "A controller finishes it. Without one, repeat its `backup restore` command" } else { "Repeat its `backup restore` command, or give it up with `--withdraw`" };
        self.has_paused().then(|| format!("{ending}. `backup restore {environment} --withdraw` says what giving it up leaves"))
    }
}
