use core::num::NonZero;
use core::{iter, slice};

use futures::{StreamExt as _, stream};
use nonempty_collections::NEVec;
use zirbana_planner::docker::guest::Guest;
use zirbana_planner::docker::{Change, Steps};
use zirbana_planner::plan::Install;
use zirbana_planner::supervisor::{self, Act};
use zirbana_types::Scope;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Drivers {
    type Fault;
    type Error: From<NEVec<Self::Fault>>;
    fn guest(&self, guest: &Guest) -> impl Future<Output = Result<(), Self::Error>>;
    fn copied(&self, version: &str, scope: Scope) -> impl Future<Output = Result<(), Self::Error>>;
    fn supervised(&self, change: &supervisor::Change) -> impl Future<Output = Result<(), Self::Error>>;
    fn contained(&self, change: Change) -> impl Future<Output = Result<(), NEVec<Self::Fault>>>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn applied<E>(changed: impl AsyncFn(Change) -> Result<(), NEVec<E>>, bound: NonZero<usize>, steps: Steps) -> Result<(), NEVec<E>> {
    let Steps { prepared, waves, cleared } = steps;
    let stages = iter::once(prepared).chain(waves).chain([cleared]).map(|mut changes| {
        changes.retain(|change| match change {
            Change::Unchanged { name: _ } => false,
            Change::Pull(_)
            | Change::CreateNetwork(_)
            | Change::RemoveNetwork { name: _ }
            | Change::CreateVolume { name: _, body: _ }
            | Change::Create(_)
            | Change::Recreate(_)
            | Change::Update { name: _, body: _ }
            | Change::Remove { name: _ } => true,
        });
        changes
    });
    for (stage, changes) in stages.enumerate().filter(|(_, changes)| !changes.is_empty()) {
        let count = changes.len();
        let failed = stream::iter(changes).map(|change| changed(change)).buffer_unordered(bound.get()).filter_map(async |outcome| outcome.err()).flat_map(stream::iter).collect().await;
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)?;
        tracing::info!(stage, changes = count, "carried out a stage of the containers' changes");
    }
    Ok(())
}

pub async fn guested<D>(drivers: &D, agent: Option<&supervisor::Change>, guest: &Guest) -> Result<(), D::Error>
where D: Drivers {
    if let Some(agent) = agent {
        drivers.supervised(agent).await?;
    }
    drivers.guest(guest).await
}

pub async fn carried<D>(drivers: &D, bound: NonZero<usize>, install: Vec<Install>, containers: Steps, daemons: &[supervisor::Change]) -> Result<(), D::Error>
where D: Drivers {
    let supervised = async |changes: &[supervisor::Change]| -> Result<(), D::Error> {
        let changing = changes.iter().filter(|change| match change.act {
            Act::Load(_) | Act::Reload(_) | Act::Write(_) | Act::Remove(_) => true,
            Act::Unchanged => false,
        });
        for change in changing {
            drivers.supervised(change).await?;
            tracing::info!(job = change.name, "carried out its change");
        }
        Ok(())
    };
    for Install { version, differs, timer } in install {
        if differs {
            drivers.copied(&version, timer.scope).await?;
            tracing::info!(version, scope = ?timer.scope, "wrote the engine's own copy");
        }
        supervised(slice::from_ref(&timer)).await?;
    }
    applied(async |change| drivers.contained(change).await, bound, containers).await?;
    supervised(daemons).await
}
