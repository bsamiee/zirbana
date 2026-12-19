use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::MountType;
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::NEVec;
use zirbana_docker::{Change, DIGEST, Guest, ImageSelector, PIN, Resource, Steps};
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
    let images = acquisitions.len();
    let acquired = fanned(acquired, bound, acquisitions, Image::selector).await;
    tracing::info!(images = images - acquired.len(), "acquired the containers' images");
    let (missing, errors) = acquired.into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
    let mut errors = errors.into_iter().flatten().map(F::from).collect::<Vec<_>>();
    let mut unavailable = BTreeSet::new();
    let Steps { prepared, waves, cleared, dependencies } = steps;
    let releasing = dependencies.ports.values().flatten().map(String::as_str).collect::<BTreeSet<_>>();
    let (deferred, prepared): (Vec<_>, Vec<_>) = prepared.into_iter().partition(|change| matches!(change, Change::Remove { name, .. } if releasing.contains(name.as_str())));
    let mut deferred = deferred.into_iter().map(|change| (change.resource(), change)).collect::<BTreeMap<_, _>>();
    let stage = async |changes: Vec<Change>| {
        let changes = changes.into_iter().filter(|change| !matches!(change, Change::Unchanged { .. })).collect::<Vec<_>>();
        let count = changes.len();
        let failed = fanned(&contained, bound, changes, Change::resource).await;
        if count > failed.len() {
            tracing::info!(changes = count - failed.len(), "carried out the containers' changes");
        }
        failed
    };
    let mut record = |failures: Vec<(Resource, NEVec<C>)>, blocked: &mut BTreeSet<Resource>| {
        for (resource, faults) in failures {
            blocked.insert(resource);
            errors.extend(faults.into_iter().map(F::from));
        }
    };
    record(stage(prepared).await, &mut unavailable);
    for wave in waves {
        let (waiting, ready): (Vec<_>, Vec<_>) = wave.into_iter().partition(|change| {
            let previous = match change.resource() {
                Resource::Container(name) => dependencies.previous.get(&name),
                _ => None,
            };
            previous.is_some_and(|name| unavailable.contains(&Resource::Container(name.clone()))) || change.units().iter().any(|unit| blocked(unit, &missing, &unavailable))
        });
        unavailable.extend(waiting.iter().map(Change::resource));
        let releases = ready
            .iter()
            .filter_map(|change| match change.resource() {
                Resource::Container(name) => dependencies.ports.get(&name),
                _ => None,
            })
            .flatten()
            .filter_map(|holder| deferred.remove(&Resource::Container(holder.clone())))
            .collect();
        record(stage(releases).await, &mut unavailable);
        let (held, ready): (Vec<_>, Vec<_>) = ready.into_iter().partition(|change| match change.resource() {
            Resource::Container(name) => dependencies.ports.get(&name).is_some_and(|holders| holders.iter().any(|holder| unavailable.contains(&Resource::Container(holder.clone())))),
            _ => false,
        });
        unavailable.extend(held.iter().map(Change::resource));
        record(stage(ready).await, &mut unavailable);
    }
    unavailable.extend(deferred.into_keys());
    let cleared = cleared
        .into_iter()
        .filter(|change| match change {
            Change::RemoveNetwork { name, .. } if let Some(members) = dependencies.cleanup.get(name) => members.iter().all(|member| !unavailable.contains(&Resource::Container(member.clone()))),
            _ => errors.is_empty() && unavailable.is_empty(),
        })
        .collect();
    let cleanup = stage(cleared).await;
    errors.extend(cleanup.into_iter().flat_map(|(_, faults)| faults).map(F::from));
    NEVec::try_from_vec(errors).map_or(Ok(()), Err)
}

async fn fanned<T, E, K>(carry: impl AsyncFn(T) -> Result<(), NEVec<E>>, bound: NonZero<usize>, items: Vec<T>, keyed: impl Fn(&T) -> K) -> Vec<(K, NEVec<E>)> {
    stream::iter(items)
        .map(async |item| {
            let key = keyed(&item);
            carry(item).await.err().map(|faults| (key, faults))
        })
        .buffer_unordered(bound.get())
        .filter_map(async |outcome| outcome)
        .collect()
        .await
}

fn blocked(change: &Change, missing: &[ImageSelector], unavailable: &BTreeSet<Resource>) -> bool {
    let helper = || missing.iter().any(|image| image.name == PIN && image.digest.as_ref() == DIGEST);
    let wanted = match change {
        Change::Create(wanted) | Change::Recreate { wanted, .. } | Change::Start { wanted, .. } => Some(wanted),
        _ => None,
    };
    change.needs_helper() && helper()
        || wanted.is_some_and(|wanted| {
            let mut bridges = wanted.body.networking_config.iter().flat_map(|config| config.endpoints_config.iter().flat_map(HashMap::keys));
            let volumes = wanted.body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).filter(|mount| mount.typ == Some(MountType::VOLUME));
            (!matches!(change, Change::Start { .. }) && missing.contains(&wanted.image))
                || bridges.any(|name| unavailable.contains(&Resource::Network(name.clone())))
                || volumes.filter_map(|mount| mount.source.as_ref()).any(|name| unavailable.contains(&Resource::Volume(name.clone())))
        })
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
    let containers = OptionFuture::from(
        containers
            .map(async |(docker, acquisitions, steps)| applied(async |image| D::acquired(docker, image).await, async |change| D::contained(docker, change).await, bound, acquisitions, steps).await),
    )
    .await;
    let daemons = stream::iter(daemons).map(Ok).try_for_each(|stage| supervised(drivers, stage)).await;
    let failed = containers.into_iter().chain([daemons]).filter_map(Result::err).flatten().collect();
    NEVec::try_from_vec(failed).map_or(Ok(()), |faults| Err(D::Error::from(faults)))
}
