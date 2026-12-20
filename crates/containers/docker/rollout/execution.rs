use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::MountType;
use futures::{StreamExt, stream};
use nonempty_collections::NEVec;

use crate::container::ImageSelector;
use crate::readiness::{DIGEST, PIN};
use crate::rollout::{Change, Resource, Steps};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Steps {
    pub async fn apply<I, A, C, F>(
        self,
        acquired: impl AsyncFn(I) -> Result<(), NEVec<A>>,
        contained: impl AsyncFn(Change) -> Result<(), NEVec<C>>,
        bound: NonZero<usize>,
        acquisitions: Vec<I>,
        selector: impl Fn(&I) -> ImageSelector,
    ) -> Result<(), NEVec<F>>
    where
        F: From<A> + From<C>,
    {
        let images = acquisitions.len();
        let acquired = execute_batch(acquired, bound, acquisitions, selector).await;
        tracing::info!(images = images - acquired.len(), "acquired the containers' images");
        let (missing, errors) = acquired.into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
        let mut errors = errors.into_iter().flatten().map(F::from).collect::<Vec<_>>();
        let mut unavailable = BTreeSet::new();
        let Self { prepared, waves, cleared, dependencies } = self;
        let releasing = dependencies.ports.values().flatten().map(String::as_str).collect::<BTreeSet<_>>();
        let (deferred, prepared): (Vec<_>, Vec<_>) = prepared.into_iter().partition(|change| matches!(change, Change::Remove { name, .. } if releasing.contains(name.as_str())));
        let mut deferred = deferred.into_iter().map(|change| (change.resource(), change)).collect::<BTreeMap<_, _>>();
        let stage = async |changes: Vec<Change>| {
            let changes = changes.into_iter().filter(|change| !matches!(change, Change::Unchanged { .. })).collect::<Vec<_>>();
            let count = changes.len();
            let failed = execute_batch(&contained, bound, changes, Change::resource).await;
            if count > failed.len() {
                tracing::info!(changes = count - failed.len(), "carried out the containers' changes");
            }
            failed
        };
        let mut record_failures = |failures: Vec<(Resource, NEVec<C>)>, blocked: &mut BTreeSet<Resource>| {
            for (resource, faults) in failures {
                blocked.insert(resource);
                errors.extend(faults.into_iter().map(F::from));
            }
        };
        let port_blocked = |resource: &Resource, failed: &BTreeSet<Resource>| match resource {
            Resource::Container(name) => dependencies.ports.get(name).is_some_and(|holders| holders.iter().any(|holder| failed.contains(&Resource::Container(holder.clone())))),
            _ => false,
        };
        record_failures(stage(prepared).await, &mut unavailable);
        for wave in waves {
            let (waiting, ready): (Vec<_>, Vec<_>) = wave.into_iter().partition(|change| {
                let resource = change.resource();
                let previous = match &resource {
                    Resource::Container(name) => dependencies.previous.get(name),
                    _ => None,
                };
                previous.is_some_and(|name| unavailable.contains(&Resource::Container(name.clone())))
                    || port_blocked(&resource, &unavailable)
                    || change.units().iter().any(|unit| blocked(unit, &missing, &unavailable))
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
            record_failures(stage(releases).await, &mut unavailable);
            let (held, ready): (Vec<_>, Vec<_>) = ready.into_iter().partition(|change| port_blocked(&change.resource(), &unavailable));
            unavailable.extend(held.iter().map(Change::resource));
            record_failures(stage(ready).await, &mut unavailable);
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
}

async fn execute_batch<T, E, K>(carry: impl AsyncFn(T) -> Result<(), NEVec<E>>, bound: NonZero<usize>, items: Vec<T>, keyed: impl Fn(&T) -> K) -> Vec<(K, NEVec<E>)> {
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
