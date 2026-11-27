use core::iter;
use core::num::NonZero;

use futures::{StreamExt as _, stream};
use nonempty_collections::NEVec;
use zirbana_planner::docker::guest::Guest;
use zirbana_planner::docker::{Change, Steps};
use zirbana_planner::plan::Install;
use zirbana_planner::supervisor;

pub trait Drivers {
    type Fault;
    type Error: From<NEVec<Self::Fault>>;
    fn guest(&self, guest: &Guest) -> impl Future<Output = Result<(), Self::Error>>;
    fn copied(&self, version: &str) -> impl Future<Output = Result<(), Self::Error>>;
    fn supervised(&self, change: &supervisor::Change) -> impl Future<Output = Result<(), Self::Error>>;
    fn contained(&self, change: Change) -> impl Future<Output = Result<(), NEVec<Self::Fault>>>;
}

pub async fn guested<D>(drivers: &D, agent: Option<&supervisor::Change>, guest: &Guest) -> Result<(), D::Error>
where D: Drivers {
    if let Some(agent) = agent {
        drivers.supervised(agent).await?;
    }
    drivers.guest(guest).await
}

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

pub async fn applied<E>(changed: impl AsyncFn(Change) -> Result<(), NEVec<E>>, bound: NonZero<usize>, steps: Steps) -> Result<(), NEVec<E>> {
    let Steps { prepared, waves, cleared } = steps;
    for step in iter::once(prepared).chain(waves).chain([cleared]) {
        let failed = stream::iter(step).map(|change| changed(change)).buffer_unordered(bound.get()).filter_map(async |outcome| outcome.err()).flat_map(stream::iter).collect().await;
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)?;
    }
    Ok(())
}
