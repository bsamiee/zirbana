//! Apply: carries out a plan through drivers, looks up procedures.
//!
//! The executor orders each change of a plan of `local` and bounds how many run at once, and the drivers carry out each one (decision 428):
//! the engine's guest before any plan of its Docker, then the engine's own copy, the `tend` timer that runs it, the containers' steps, and the
//! daemons in the order of their plan (decisions 399, 407, 440, and 488).

use core::num::NonZero;

use futures::{StreamExt as _, stream};
use nonempty_collections::NEVec;
use zirbana_planner::docker::{Change, Steps};
use zirbana_planner::guest::Guest;
use zirbana_planner::plan::Install;
use zirbana_planner::supervisor;

/// What a host's drivers carry out of a plan of `local`, one call per kind of change.
pub trait Drivers {
    /// What one change of the containers fails at.
    type Fault;
    /// What a change fails at, each failure of one step of the containers among them.
    type Error: From<NEVec<Self::Fault>>;
    /// Carries out what the engine's guest needs on a Mac.
    fn guest(&self, guest: &Guest) -> impl Future<Output = Result<(), Self::Error>>;
    /// Writes the engine's own copy of `version`.
    fn copied(&self, version: &str) -> impl Future<Output = Result<(), Self::Error>>;
    /// Carries out one change of the host's supervisor: a daemon's, the timer's, or the guest's agent's.
    fn supervised(&self, change: &supervisor::Change) -> impl Future<Output = Result<(), Self::Error>>;
    /// Carries out one change of the containers on the host's Docker.
    fn contained(&self, change: Change) -> impl Future<Output = Result<(), NEVec<Self::Fault>>>;
}

/// Carries out what the engine's guest needs, the guest's agent booted out first where `agent` is its removal, since the agent of
/// `start: 'login'` would start the guest again under the step (decision 440).
pub async fn guested<D>(drivers: &D, agent: Option<&supervisor::Change>, guest: &Guest) -> Result<(), D::Error>
where D: Drivers {
    if let Some(agent) = agent {
        drivers.supervised(agent).await?;
    }
    drivers.guest(guest).await
}

/// Carries out a plan of `local` after its guest, the first failure ending it.
///
/// The engine's own copy is written where it differs, then the timer that runs it changes, then the containers' steps run at most `bound`
/// changes of one step at once, a step's failures joined, then each daemon's change in turn, each ending once a daemon it loaded passes its
/// probe (decisions 225 and 488).
pub async fn carried<D>(drivers: &D, bound: NonZero<usize>, install: Install, containers: Steps, daemons: &[supervisor::Change]) -> Result<(), D::Error>
where D: Drivers {
    let Install { version, differs, timer } = install;
    if differs {
        drivers.copied(&version).await?;
    }
    drivers.supervised(&timer).await?;
    tracing::info!(version, "installed the engine's own copy and its timer");
    applied(async |change| drivers.contained(change).await, bound, containers).await?;
    tracing::info!(bound, "carried out the containers' steps");
    for change in daemons {
        drivers.supervised(change).await?;
        tracing::info!(daemon = change.name, "changed");
    }
    Ok(())
}

/// Carries out the steps of a plan of `local` in their order through the driver's `changed`, at most `bound` changes of one step at once, each
/// change of a step run to its end.
///
/// A step that fails ends the apply with every failure of each of its changes, so no later step runs over what it left undone.
pub async fn applied<E>(changed: impl AsyncFn(Change) -> Result<(), NEVec<E>>, bound: NonZero<usize>, steps: Steps) -> Result<(), NEVec<E>> {
    let Steps { prepared, wanted, pooled, cleared } = steps;
    for step in [prepared, wanted, pooled, cleared] {
        let failed = stream::iter(step).map(|change| changed(change)).buffer_unordered(bound.get()).filter_map(async |outcome| outcome.err()).flat_map(stream::iter).collect().await;
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)?;
    }
    Ok(())
}
