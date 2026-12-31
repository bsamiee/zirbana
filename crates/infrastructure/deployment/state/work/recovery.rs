use core::error::Error;
use std::collections::BTreeSet;

use jiff::Timestamp;
use uuid::Uuid;
use zirbana::reference::{Address, Id, Kind, RecordedName};
use zirbana_postgres::docker::{Ready, Recovered, RecoveredLogins, RecoveryEnd, Serving, Successor};
use zirbana_postgres::pgbackrest::Recovery;
use zirbana_provisioning::procedure::{Cause, Undo};

use super::continuity::{Pause, RecoveryStage, RestorePhase};
use super::{Infrastructure, stored};

// --- [TYPES] ---------------------------------------------------------------------------

#[stored(schemars::JsonSchema)]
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
    pub unsent: BTreeSet<String> = BTreeSet::new(),
}

#[stored(stage)]
pub enum ReturnStage {
    Staging,
    Pausing { pause: Pause, recovered: Successor<Recovered> },
    Sealing { pause: Pause, recovered: Successor<Recovered> },
    Installing { pause: Pause, recovered: Box<Successor<Recovered>>, ready: Successor<Ready> },
    Resuming { pause: Pause, server: RecoveredServer },
    Archiving { serving: Successor<Serving> },
    Ending { server: RecoveredServer },
    Undoing { pause: Option<Pause>, reason: String },
}

#[stored]
pub enum RecoveredServer {
    Ready(Successor<Ready>),
    Serving(Successor<Serving>),
}

impl RecoveredServer {
    pub(crate) const fn result(&self) -> (RecoveryEnd, &RecoveredLogins) {
        match self {
            Self::Ready(Successor { stage: Ready { end, logins }, .. }) | Self::Serving(Successor { stage: Serving { end, logins }, .. }) => (*end, logins),
        }
    }

    pub(crate) const fn recovery(&self) -> &Recovery {
        match self {
            Self::Ready(server) => server.recovery(),
            Self::Serving(server) => server.recovery(),
        }
    }
}

zirbana::Rewrite! { Infrastructure: Successor, Successor<Ready>, Successor<Recovered>, Successor<Serving> }

// --- [OPERATIONS] ----------------------------------------------------------------------

impl RecoveryStage for ReturnStage {
    const FIRST: Self = Self::Staging;

    fn phase(&self) -> RestorePhase {
        match self {
            Self::Staging => RestorePhase { begins_unclaimed: true, .. },
            Self::Pausing { .. } | Self::Sealing { .. } => RestorePhase { has_paused: true, .. },
            Self::Installing { .. } | Self::Resuming { .. } | Self::Undoing { pause: Some(_), .. } => RestorePhase { has_paused: true, finishes_alone: true, .. },
            Self::Archiving { .. } => RestorePhase { finishes_alone: true, begins_unclaimed: true, .. },
            Self::Ending { .. } | Self::Undoing { pause: None, .. } => RestorePhase { finishes_alone: true, .. },
        }
    }

    fn undo<E: Error>(self, cause: Cause<'_, E>) -> Undo<Self> {
        match (self, &cause) {
            (Self::Staging, _) => Undo::Stage(Self::Undoing { pause: None, reason: cause.to_string() }),
            (Self::Pausing { pause, .. } | Self::Sealing { pause, .. }, _) => Undo::Stage(Self::Undoing { pause: Some(pause), reason: cause.to_string() }),
            (Self::Resuming { server, .. } | Self::Ending { server }, Cause::Withdrawn(_)) => Undo::Stage(Self::Ending { server }),
            (Self::Archiving { serving }, Cause::Withdrawn(_)) => Undo::Stage(Self::Ending { server: RecoveredServer::Serving(serving) }),
            (Self::Undoing { pause: Some(_), reason }, Cause::Withdrawn(_)) => Undo::Stage(Self::Undoing { pause: None, reason }),
            (Self::Undoing { pause: None, .. }, Cause::Withdrawn(_)) => Undo::Nothing,
            (Self::Installing { .. }, _) | (Self::Resuming { .. } | Self::Archiving { .. } | Self::Ending { .. } | Self::Undoing { .. }, Cause::Failed(_)) => Undo::Irreversible,
        }
    }
}
