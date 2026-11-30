use core::iter;
use core::num::NonZero;

use futures::{StreamExt as _, stream};
use nonempty_collections::NEVec;
use zirbana_document::Scope;
use zirbana_planner::docker::guest::Guest;
use zirbana_planner::docker::{Change, Steps};
use zirbana_planner::plan::Install;
use zirbana_planner::supervisor::{self, Act};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Drivers {
    type Fault;
    type Error: From<NEVec<Self::Fault>>;
    type Docker;
    fn guest(&self, guest: &Guest) -> impl Future<Output = Result<(), Self::Error>> + Send;
    fn copied(&self, version: &str, scope: Scope) -> impl Future<Output = Result<(), Self::Error>> + Send;
    fn supervised(&self, change: &supervisor::Change) -> impl Future<Output = Result<(), Self::Fault>> + Send;
    fn contained(docker: &Self::Docker, change: Change) -> impl Future<Output = Result<(), NEVec<Self::Fault>>> + Send;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn applied<F>(contained: impl AsyncFn(Change) -> Result<(), NEVec<F>>, bound: NonZero<usize>, steps: Steps) -> Result<(), NEVec<F>> {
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
        let failed = stream::iter(changes).map(|change| contained(change)).buffer_unordered(bound.get()).filter_map(async |outcome| outcome.err()).flat_map(stream::iter).collect().await;
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)?;
        tracing::info!(stage, changes = count, "carried out a stage of the containers' changes");
    }
    Ok(())
}

async fn supervised<'stage, D, S>(drivers: &D, stage: S) -> Result<(), NEVec<D::Fault>>
where
    D: Drivers,
    S: IntoIterator<Item = &'stage supervisor::Change>,
{
    let changing = stream::iter(stage.into_iter().filter(|change| match change.act {
        Act::Load(_) | Act::Reload { files: _, within: _ } | Act::Write(_) | Act::Remove { paths: _, within: _ } => true,
        Act::Unchanged => false,
    }));
    let outcomes = changing.then(async |job| drivers.supervised(job).await.inspect(|()| tracing::info!(job = job.name, "carried out its change")));
    let failed = outcomes.filter_map(async |outcome| outcome.err()).collect().await;
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)
}

pub async fn guested<D>(drivers: &D, agent: Option<&supervisor::Change>, guest: &Guest) -> Result<(), D::Error>
where D: Drivers {
    supervised(drivers, agent).await?;
    drivers.guest(guest).await
}

pub async fn carried<D>(drivers: &D, bound: NonZero<usize>, install: Vec<Install>, containers: Option<(&D::Docker, Steps)>, daemons: &[Vec<supervisor::Change>]) -> Result<(), D::Error>
where D: Drivers {
    for Install { version, differs, timer } in install {
        if differs {
            drivers.copied(&version, timer.scope).await?;
            tracing::info!(version, scope = ?timer.scope, "wrote the engine's own copy");
        }
        supervised(drivers, [&timer]).await?;
    }
    if let Some((docker, steps)) = containers {
        applied(async |change| D::contained(docker, change).await, bound, steps).await?;
    }
    for stage in daemons {
        supervised(drivers, stage).await?;
    }
    Ok(())
}
