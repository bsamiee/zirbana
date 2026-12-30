use core::{future::ready, ops::ControlFlow, time::Duration};

use futures::TryStreamExt;
use jiff::Timestamp;
use serde::Serialize;
use uuid::Uuid;
use zirbana_accounts::{Deadline, Identity, Location, ObjectReference, Observation, Pending, Provider, ProviderError, Refusal, Supplier, is_same};

use crate::attachments::Slot;
use crate::machines::{Change, Machine, Power, PowerState};

// --- [VALUES] --------------------------------------------------------------------------

const ATTEMPT: Duration = Duration::from_mins(2);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "lowercase")]
pub enum Evidence {
    Off,
    Suspended,
    Deleted,
    Absent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    Cut,
    Deletion,
}

#[must_use]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[display("server {} was {evidence} at {at}", server.id)]
pub struct Halted {
    server: Identity,
    location: Location,
    evidence: Evidence,
    #[schemars(with = "String")]
    at: Timestamp,
}

impl Halted {
    #[must_use]
    pub fn of(machine: &Observation<Machine>, read_at: Timestamp) -> Option<Self> {
        let stays_off = !machine.is_pending() && machine.observed.recovery.is_none();
        let evidence = match machine.observed.power {
            PowerState::Deleted => Evidence::Deleted,
            PowerState::Stopped if stays_off => Evidence::Off,
            PowerState::Suspended if stays_off => Evidence::Suspended,
            PowerState::Starting
            | PowerState::Running
            | PowerState::Paused
            | PowerState::Stopping
            | PowerState::ShutDown
            | PowerState::Stopped
            | PowerState::Suspended
            | PowerState::Deleting
            | PowerState::Unknown => return None,
        };
        Some(Self { server: machine.identity.clone(), location: machine.location.clone(), evidence, at: read_at })
    }

    pub async fn read(machines: &dyn Supplier<Machine>, server: &ObjectReference) -> Result<Option<Self>, ProviderError> {
        let (provider, at) = (machines.provider(), Timestamp::now());
        if let Some(current) = machines.recorded(server).await? {
            return Ok(Self::of(&current, at));
        }
        let is_this = |machine: &Observation<Machine>| ready(is_same(provider, &machine.identity.immutable, &server.identity.immutable));
        if let Some(renamed) = machines.list().try_filter(is_this).try_next().await? {
            return Self::of(&renamed, at).map(Some).ok_or_else(|| provider.refuse(&server.identity.id, Refusal::Replaced));
        }
        let is_same_account = server.account.is_some() || machines.account().await?.is_none();
        is_same_account.ok_or_else(|| provider.refuse(&server.identity.id, "it was recorded without its account, and the login in use can belong to another one"))?;
        let location = server.scope.as_ref().map_or_else(|| machines.location(), |scope| &scope.location).clone();
        Ok(Some(Self { server: server.identity.clone(), location, evidence: Evidence::Absent, at }))
    }

    pub fn confirm<T>(&self, provider: Provider, current: Option<Observation<T>>) -> Result<Option<Observation<T>>, ProviderError> {
        current.map(|current| self.server.confirm(provider, Some(current))).transpose()
    }

    #[must_use]
    pub const fn server(&self) -> &Identity { &self.server }

    #[must_use]
    pub const fn location(&self) -> &Location { &self.location }

    #[must_use]
    pub const fn evidence(&self) -> Evidence { self.evidence }

    #[must_use]
    pub const fn at(&self) -> Timestamp { self.at }

    #[must_use]
    pub const fn slot(&self) -> Slot<'_> { Slot { machine: self.server.id.as_str(), location: Some(&self.location), .. } }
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
            Ending::Cut => Box::pin(machines.settle(server, &Change::Power(Power::Cut), request, deadline.left().min(ATTEMPT))).await.map(Some),
            Ending::Deletion => Box::pin(machines.remove(server, request)).await.map(|_| None),
        };
        let error = match (Halted::read(machines, server).await, ended) {
            (Ok(Some(halted)), _) => return Ok(ControlFlow::Break(halted)),
            (Err(error), _) | (_, Err(error)) => error,
            (Ok(None), Ok(Some(Observation { identity, observed: Machine { recovery: Some(recovery), .. }, .. }))) =>
                machines.provider().refuse(format_args!("{}, {recovery}", identity.id), Refusal::State("it can run again without its owner")),
            (Ok(None), Ok(Some(_))) => machines.provider().refuse(&server.identity.id, Refusal::State("it ran again after its stop")),
            (Ok(None), Ok(None)) => machines.provider().refuse(&server.identity.id, Refusal::State("its deletion is still under way")),
        };
        let after = error.retry_after();
        match FenceError::from(error) {
            failure @ FenceError::Failed(_) => Err(failure),
            reason @ FenceError::Unproven(_) => Ok(ControlFlow::Continue(Pending { reason, after })),
        }
    };
    deadline.poll(attempt, |last| last.unwrap_or(FenceError::Unproven(ProviderError::TimedOut))).await
}
