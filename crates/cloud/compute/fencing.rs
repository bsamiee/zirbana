use core::{fmt, future::ready, ops::ControlFlow, time::Duration};

use futures::TryStreamExt;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Deadline, ObjectReference, Observation, ProviderError, Refusal, Supplier};

use crate::attachments::{Attachment, Placement};
use crate::machines::{Change, Machine, Power, PowerState};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[schemars(rename = "ServerEvidence")]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum Evidence {
    Off,
    Suspended,
    Gone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    Cut,
    Deletion,
}

#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Halted {
    pub mut(self) place: Attachment,
    pub mut(self) server: Option<Observation<Machine>>,
    pub mut(self) evidence: Evidence,
    pub mut(self) at: Timestamp,
}

impl Halted {
    pub fn of(machine: &Observation<Machine>, read_at: Timestamp) -> Option<Self> {
        let evidence = match machine.observed.power {
            PowerState::Stopped => Evidence::Off,
            PowerState::Suspended => Evidence::Suspended,
            PowerState::Deleted => Evidence::Gone,
            PowerState::Starting | PowerState::Running | PowerState::Paused | PowerState::Stopping | PowerState::ShutDown | PowerState::Deleting | PowerState::Unknown => return None,
        };
        let can_return = evidence != Evidence::Gone && (machine.is_pending() || machine.observed.recovery.is_some());
        (!can_return).then(|| Self { place: Placement { machine, interface: None }.into(), server: Some(machine.clone()), evidence, at: read_at })
    }

    pub async fn read(machines: &dyn Supplier<Machine>, server: &ObjectReference) -> Result<Result<Self, Observation<Machine>>, ProviderError> {
        let (id, provider, at) = (&server.identity.id, machines.provider(), Timestamp::now());
        if let Some(current) = machines.recorded(server).await? {
            return Ok(Self::of(&current, at).ok_or(current));
        }
        let is_this = |machine: &Observation<Machine>| ready(machine.identity.immutable.eq_ignore_ascii_case(&server.identity.immutable));
        if let Some(renamed) = machines.list().try_filter(is_this).try_next().await? {
            return Self::of(&renamed, at).map(Ok).ok_or_else(|| provider.refuse(id, Refusal::Replaced));
        }
        let is_same_account = server.account.is_some() || machines.account().await?.is_none();
        is_same_account.ok_or_else(|| provider.refuse(id, "it was recorded without its account, and the login in use can belong to another one"))?;
        let location = server.scope.as_ref().map_or_else(|| machines.location(), |scope| &scope.location).clone();
        Ok(Ok(Self { place: Attachment { location, ..server.into() }, server: None, evidence: Evidence::Gone, at }))
    }

    pub fn frees(&self, held: &Attachment) -> bool { self.evidence != Evidence::Suspended && self.place.is_on(held) }
}

impl fmt::Display for Halted {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "server {} was {} at {}", self.place.machine, self.evidence, self.at) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn fence(machines: &dyn Supplier<Machine>, server: &ObjectReference, ending: Ending, request: Uuid, within: Duration) -> Result<Halted, ProviderError> {
    let deadline = Deadline::with(within, machines.limits().pauses);
    let attempt = async || {
        let ended = match ending {
            Ending::Cut => Box::pin(machines.settle(server, &Change::Power(Power::Cut), request, deadline.left().min(Duration::from_mins(2)))).await.map(drop),
            Ending::Deletion => Box::pin(machines.remove(server, request)).await.map(drop),
        };
        let error = match Halted::read(machines, server).await {
            Ok(Ok(halted)) => return Ok(ControlFlow::Break(halted)),
            Ok(Err(Observation { identity, observed: Machine { state, recovery, .. }, .. })) => ended.err().unwrap_or_else(|| {
                let present = recovery.map_or_else(|| format!("which its supplier reports as {state}"), |recovery| recovery.to_string());
                machines.provider().refuse(format_args!("{}, {present}", identity.id), Refusal::State("nothing proves that it stays off"))
            }),
            Err(unread) => unread,
        };
        if error.is_final() { Err(error) } else { Ok(ControlFlow::Continue(error.into())) }
    };
    deadline.poll(attempt, |last| last.unwrap_or(ProviderError::TimedOut)).await
}
