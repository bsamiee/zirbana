use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use nonempty_collections::NEVec;
use zirbana_registry::PinnedImage;

use crate::client::Docker;
use crate::containers::health::IMAGES;
use crate::containers::volume_mounts;
use crate::errors::DockerError;
use crate::images::ImageReference;
use crate::projects::Project;
use crate::projects::plan::{Change, Dependencies, Plan, Resource};
use crate::projects::replacement::Retention;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn apply_plan(&self, project: &Project, plan: Plan, images: Vec<PinnedImage>, retained: &BTreeSet<String>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        let apply = async |change: Change| {
            let retention = match &change {
                Change::Recreate { spec, .. } if retained.contains(&spec.name) => Retention::KeepRunning,
                _ => Retention::Remove,
            };
            Box::pin(self.apply_change(project, change, retention)).await
        };
        plan.execute(images, async |image| self.acquire(&image, None).await.map(drop).map_err(NEVec::from), apply, bound).await
    }

    pub async fn apply_change(&self, project: &Project, change: Change, retention: Retention) -> Result<(), NEVec<DockerError>> {
        match change {
            Change::CreateNetwork(request) => Ok(self.ensure_network(&project.namespace, *request).await.map(drop)?),
            Change::RemoveNetwork { name, id } => Ok(self.remove_network(&name, &id).await?),
            Change::CreateVolume { name, mut body } => {
                body.name = Some(name);
                Ok(self.ensure_volume(&project.namespace, *body).await.map(drop)?)
            }
            Change::Create(spec) => self.install(&spec).await,
            Change::Replace(set) => Box::pin(set.apply(self)).await,
            Change::Recreate { id, spec, .. } => Box::pin(self.recreate(&spec, &id, retention)).await,
            Change::Start { id, spec, update } => {
                if let Some(body) = update {
                    self.api().update_container(&id, *body).await.map_err(DockerError::from)?;
                }
                self.upload(&id, &spec.uploads).await?;
                self.start(&spec, &id).await
            }
            Change::Update { id, body, .. } => Ok(self.api().update_container(&id, *body).await.map_err(DockerError::from)?),
            Change::Probe { id, spec } => self.wait_ready(&spec, &id).await,
            Change::Unchanged { .. } => Ok(()),
            Change::Remove { id, .. } => Ok(self.stop_and_remove(&id).await?),
        }
    }
}

impl Plan {
    pub async fn execute<E>(
        self,
        images: Vec<PinnedImage>,
        acquire: impl AsyncFn(PinnedImage) -> Result<(), NEVec<E>>,
        apply: impl AsyncFn(Change) -> Result<(), NEVec<E>>,
        bound: NonZero<usize>,
    ) -> Result<(), NEVec<E>> {
        let Self { create, levels, remove, dependencies } = self;
        let wanted = images.len();
        let (missing, unacquired): (Vec<_>, Vec<_>) = batch(images, |image| ImageReference::from(image), &acquire, bound).await.into_iter().unzip();
        tracing::info!(images = wanted - missing.len(), "acquired the containers' images");
        let mut failures = unacquired.into_iter().flatten().collect::<Vec<_>>();
        let mut unavailable = BTreeSet::new();
        let stage = async |changes: Vec<Change>| {
            let changes = changes.into_iter().filter(|change| !matches!(change, Change::Unchanged { .. })).collect::<Vec<_>>();
            let count = changes.len();
            let failed = batch(changes, Change::resource, &apply, bound).await;
            if count > failed.len() {
                tracing::info!(changes = count - failed.len(), "applied the containers' changes");
            }
            failed
        };
        let mut record = |outcomes: Vec<(Resource, NEVec<E>)>, blocked: &mut BTreeSet<Resource>| {
            for (resource, faults) in outcomes {
                blocked.insert(resource);
                failures.extend(faults);
            }
        };
        let releasing = dependencies.ports.values().flatten().collect::<BTreeSet<_>>();
        let (deferred, create): (Vec<_>, Vec<_>) = create.into_iter().partition(|change| matches!(change, Change::Remove { name, .. } if releasing.contains(name)));
        let mut deferred = deferred.into_iter().map(|change| (change.resource(), change)).collect::<BTreeMap<_, _>>();
        record(stage(create).await, &mut unavailable);
        for level in levels {
            let (blocked, unblocked): (Vec<_>, Vec<_>) = level.into_iter().partition(|change| dependencies.blocks(change, &missing, &unavailable));
            unavailable.extend(blocked.iter().map(Change::resource));
            let holders = unblocked.iter().map(Change::resource).collect::<Vec<_>>();
            let releases = holders.iter().flat_map(|resource| dependencies.port_holders(resource)).filter_map(|holder| deferred.remove(&holder)).collect();
            record(stage(releases).await, &mut unavailable);
            let (held, ready): (Vec<_>, Vec<_>) = unblocked.into_iter().partition(|change| dependencies.port_holders(&change.resource()).any(|holder| unavailable.contains(&holder)));
            unavailable.extend(held.iter().map(Change::resource));
            record(stage(ready).await, &mut unavailable);
        }
        unavailable.extend(deferred.into_keys());
        let remove = remove
            .into_iter()
            .filter(|change| match change {
                Change::RemoveNetwork { name, .. } if let Some(members) = dependencies.networks.get(name) => members.iter().all(|member| !unavailable.contains(&Resource::Container(member.clone()))),
                _ => failures.is_empty() && unavailable.is_empty(),
            })
            .collect();
        failures.extend(stage(remove).await.into_iter().flat_map(|(_, faults)| faults));
        NEVec::try_from_vec(failures).map_or(Ok(()), Err)
    }
}

impl Dependencies {
    fn port_holders(&self, resource: &Resource) -> impl Iterator<Item = Resource> {
        let holders = match resource {
            Resource::Container(name) => self.ports.get(name),
            Resource::Network(_) | Resource::Volume(_) => None,
        };
        holders.into_iter().flatten().cloned().map(Resource::Container)
    }

    fn blocks(&self, change: &Change, missing: &[ImageReference], unavailable: &BTreeSet<Resource>) -> bool {
        let resource = change.resource();
        let previous = match &resource {
            Resource::Container(name) => self.previous.get(name).cloned().map(Resource::Container),
            Resource::Network(_) | Resource::Volume(_) => None,
        };
        let lacks = |member: &Change| {
            let installed = member.installs();
            let joined = match member {
                Change::Start { spec, .. } => Some(spec.as_ref()),
                _ => installed,
            };
            member.needs_probe_image() && missing.iter().any(|image| image.name == IMAGES.curl)
                || installed.is_some_and(|spec| missing.contains(&spec.image))
                || joined.is_some_and(|spec| {
                    spec.networks().any(|(name, _)| unavailable.contains(&Resource::Network(name.clone())))
                        || volume_mounts(&spec.body).filter_map(|mount| mount.source.clone()).any(|volume| unavailable.contains(&Resource::Volume(volume)))
                })
        };
        previous.is_some_and(|previous| unavailable.contains(&previous)) || self.port_holders(&resource).any(|holder| unavailable.contains(&holder)) || change.members().iter().any(lacks)
    }
}

async fn batch<T, K, E>(items: Vec<T>, keyed: impl Fn(&T) -> K, run: &impl AsyncFn(T) -> Result<(), NEVec<E>>, bound: NonZero<usize>) -> Vec<(K, NEVec<E>)> {
    stream::iter(items)
        .map(async |item| {
            let key = keyed(&item);
            run(item).await.err().map(|faults| (key, faults))
        })
        .buffer_unordered(bound.get())
        .filter_map(async |outcome| outcome)
        .collect()
        .await
}
