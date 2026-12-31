use core::{fmt, future::ready, ops::ControlFlow, time::Duration};

use futures::TryStreamExt;
use jiff::Timestamp;
use uuid::Uuid;
use zirbana_accounts::{Deadline, Identity, Location, Lookup, ObjectReference, Observation, Pending, ProviderError, Refusal, Supplier};

use crate::machines::{Change, Machine, Power, PowerState};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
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
    pub mut(self) server: Identity,
    pub mut(self) location: Location,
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
        (!can_return).then(|| Self { server: machine.identity.clone(), location: machine.location.clone(), evidence, at: read_at })
    }

    pub async fn read(machines: &dyn Supplier<Machine>, server: &ObjectReference) -> Result<(Option<Observation<Machine>>, Option<Self>), ProviderError> {
        let (provider, at) = (machines.provider(), Timestamp::now());
        if let Some(current) = machines.recorded(server).await? {
            let halted = Self::of(&current, at);
            return Ok((Some(current), halted));
        }
        let is_this = |machine: &Observation<Machine>| ready(machine.identity.immutable.eq_ignore_ascii_case(&server.identity.immutable));
        if let Some(renamed) = machines.list().try_filter(is_this).try_next().await? {
            return Self::of(&renamed, at).map(|halted| (None, Some(halted))).ok_or_else(|| provider.refuse(&server.identity.id, Refusal::Replaced));
        }
        let is_same_account = server.account.is_some() || machines.account().await?.is_none();
        is_same_account.ok_or_else(|| provider.refuse(&server.identity.id, "it was recorded without its account, and the login in use can belong to another one"))?;
        let location = server.scope.as_ref().map_or_else(|| machines.location(), |scope| &scope.location).clone();
        Ok((None, Some(Self { server: server.identity.clone(), location, evidence: Evidence::Gone, at })))
    }

    pub async fn present(&self, machines: &dyn Supplier<Machine>) -> Result<Option<Observation<Machine>>, ProviderError> {
        let current = machines.find(Lookup::Id(&self.server.id)).await?;
        current.map(|current| self.server.confirm(machines.provider(), Some(current))).transpose()
    }
}

impl fmt::Display for Halted {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "server {} was {} at {}", self.server.id, self.evidence, self.at) }
}

#[derive(Debug, thiserror::Error)]
pub enum FenceError {
    #[error("the server may still run")]
    Unproven(#[source] ProviderError),
    #[error(transparent)]
    Failed(ProviderError),
}

impl From<ProviderError> for FenceError {
    fn from(error: ProviderError) -> Self {
        let is_final = match (error.refusal(), error.status()) {
            _ if !error.is_rejected() => false,
            (Some(refusal), _) => !matches!(refusal, Refusal::State(_)),
            (None, status) => status.is_some_and(|status| status.is_client_error() && !matches!(status.as_u16(), 408 | 409 | 429)),
        };
        if is_final { Self::Failed(error) } else { Self::Unproven(error) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn fence(machines: &dyn Supplier<Machine>, server: &ObjectReference, ending: Ending, request: Uuid, within: Duration) -> Result<Halted, FenceError> {
    let deadline = Deadline::with(within, machines.limits().pauses);
    let attempt = async || {
        let ended = match ending {
            Ending::Cut => Box::pin(machines.settle(server, &Change::Power(Power::Cut), request, deadline.left().min(Duration::from_mins(2)))).await.map(Some),
            Ending::Deletion => Box::pin(machines.remove(server, request)).await.map(|_| None),
        };
        let error = match (Halted::read(machines, server).await, ended) {
            (Ok((_, Some(halted))), _) => return Ok(ControlFlow::Break(halted)),
            (Err(error), _) | (_, Err(error)) => error,
            (Ok((_, None)), Ok(Some(Observation { identity, observed: Machine { recovery: Some(recovery), .. }, .. }))) =>
                machines.provider().refuse(format_args!("{}, {recovery}", identity.id), Refusal::State("it can run again without its owner")),
            (Ok((_, None)), Ok(Some(_))) => machines.provider().refuse(&server.identity.id, Refusal::State("it ran again after its stop")),
            (Ok((_, None)), Ok(None)) => machines.provider().refuse(&server.identity.id, Refusal::State("its deletion is still under way")),
        };
        let after = error.retry_after();
        match FenceError::from(error) {
            failure @ FenceError::Failed(_) => Err(failure),
            reason @ FenceError::Unproven(_) => Ok(ControlFlow::Continue(Pending { reason, after })),
        }
    };
    deadline.poll(attempt, |last| last.unwrap_or(FenceError::Unproven(ProviderError::TimedOut))).await
}
