use core::iter;
use core::num::NonZero;

use futures::future::OptionFuture;
use futures::{StreamExt as _, TryStreamExt as _, stream};
use nonempty_collections::NEVec;
use zirbana_docker::{Change, Guest, Steps};
use zirbana_document::Scope;
use zirbana_image::Image;
use zirbana_supervisor::{Act, Install};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Drivers {
    type Fault;
    type Error: From<NEVec<Self::Fault>>;
    type Docker;
    fn guest(&self, guest: &Guest) -> impl Future<Output = Result<(), Self::Error>> + Send;
    fn copied(&self, version: &str, scope: Scope) -> impl Future<Output = Result<(), Self::Error>> + Send;
    fn supervised(&self, change: &zirbana_supervisor::Change) -> impl Future<Output = Result<(), Self::Fault>> + Send;
    fn acquired(docker: &Self::Docker, image: Image) -> impl Future<Output = Result<(), NEVec<Self::Fault>>> + Send;
    fn contained(docker: &Self::Docker, change: Change) -> impl Future<Output = Result<(), NEVec<Self::Fault>>> + Send;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn applied<A, C, F>(
    acquired: impl AsyncFn(Image) -> Result<(), NEVec<A>>,
    contained: impl AsyncFn(Change) -> Result<(), NEVec<C>>,
    bound: NonZero<usize>,
    acquisitions: Vec<Image>,
    steps: Steps,
) -> Result<(), NEVec<F>>
where
    F: From<A> + From<C>,
{
    async fn fanned<T, E, F>(carry: impl AsyncFn(T) -> Result<(), NEVec<E>>, bound: NonZero<usize>, items: Vec<T>) -> Result<(), NEVec<F>>
    where F: From<E> {
        let failed = stream::iter(items).map(|item| carry(item)).buffer_unordered(bound.get()).filter_map(async |outcome| outcome.err()).flat_map(stream::iter).map(F::from).collect().await;
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)
    }
    let images = acquisitions.len();
    fanned(acquired, bound, acquisitions).await?;
    tracing::info!(images, "acquired the containers' images");
    let Steps { prepared, waves, cleared } = steps;
    let stages = iter::once(prepared).chain(waves).chain([cleared]).map(|mut changes| {
        changes.retain(|change| match change {
            Change::Unchanged { name: _ } => false,
            Change::CreateNetwork(_)
            | Change::RemoveNetwork { name: _ }
            | Change::CreateVolume { name: _, body: _ }
            | Change::Create(_)
            | Change::Recreate(_)
            | Change::Update { name: _, body: _ }
            | Change::Remove { name: _ } => true,
        });
        changes
    });
    stream::iter(stages.enumerate().filter(|(_, changes)| !changes.is_empty()))
        .map(Ok)
        .try_for_each(async |(stage, changes)| {
            let count = changes.len();
            fanned(&contained, bound, changes).await.inspect(|()| tracing::info!(stage, changes = count, "carried out a stage of the containers' changes"))
        })
        .await
}

async fn supervised<'stage, D, S>(drivers: &D, stage: S) -> Result<(), NEVec<D::Fault>>
where
    D: Drivers,
    S: IntoIterator<Item = &'stage zirbana_supervisor::Change>,
{
    let changing = stream::iter(stage.into_iter().filter(|change| match change.act {
        Act::Load(_) | Act::Reload(_) | Act::Write(_) | Act::Remove(_) => true,
        Act::Unchanged => false,
    }));
    let outcomes = changing.then(async |job| drivers.supervised(job).await.inspect(|()| tracing::info!(job = job.name, "carried out its change")));
    let failed = outcomes.filter_map(async |outcome| outcome.err()).collect().await;
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)
}

pub async fn guested<D>(drivers: &D, agent: Option<&zirbana_supervisor::Change>, guest: &Guest) -> Result<(), D::Error>
where D: Drivers {
    supervised(drivers, agent).await?;
    drivers.guest(guest).await
}

pub async fn carried<D>(
    drivers: &D,
    bound: NonZero<usize>,
    install: Vec<Install>,
    containers: Option<(&D::Docker, Vec<Image>, Steps)>,
    daemons: &[Vec<zirbana_supervisor::Change>],
) -> Result<(), D::Error>
where
    D: Drivers,
{
    stream::iter(install)
        .map(Ok)
        .try_for_each(async |Install { version, differs, timer }| {
            OptionFuture::from(differs.then(|| drivers.copied(&version, timer.scope)))
                .await
                .transpose()?
                .into_iter()
                .for_each(|()| tracing::info!(version, scope = ?timer.scope, "wrote the engine's own copy"));
            supervised(drivers, [&timer]).await.map_err(D::Error::from)
        })
        .await?;
    OptionFuture::from(
        containers
            .map(async |(docker, acquisitions, steps)| applied(async |image| D::acquired(docker, image).await, async |change| D::contained(docker, change).await, bound, acquisitions, steps).await),
    )
    .await
    .transpose()?;
    stream::iter(daemons).map(Ok).try_for_each(|stage| supervised(drivers, stage)).await.map_err(D::Error::from)
}
