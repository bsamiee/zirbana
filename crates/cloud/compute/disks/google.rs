use core::future::ready;
use core::num::NonZero;
use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::future::join_all;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use google_cloud_compute_v1::model::{self, AttachedDisk, DisksResizeRequest, RegionDisksResizeRequest, disk, disks, instances, region_disks, snapshot};
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{self, Mutation, Native, Path, last, marks, resource_path, zone_of};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Kind, Location, Lookup, Natives, Observation, Operation, Owner, ProviderError, Submission};

use super::{Attachment, Change, Disk, DiskKind, Request, Snapshot, bytes, check_source};
use crate::machines::google::PROVIDER;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Attachable<N> {
    pub(crate) native: N,
    instances: Arc<OnceCell<HashMap<String, model::Instance>>>,
}

impl<N: Native> Attachable<N> {
    pub(crate) fn listed(rows: BoxStream<'_, Result<N, ProviderError>>) -> BoxStream<'_, Result<Self, ProviderError>> {
        let instances = Arc::default();
        rows.map_ok(move |native| Self { native, instances: Arc::clone(&instances) }).boxed()
    }

    pub(crate) async fn attached(&self, project: &Project, users: &[String], holds: impl Fn(&model::Instance) -> Option<String>) -> Result<Vec<Attachment>, ProviderError> {
        let held = users.iter().map(async |user| match model::Instance::path(project, &project.location, user) {
            Ok(path) => {
                let interface = match self.instances.get_or_init(|| instances(project)).await.get(resource_path(user)) {
                    Some(instance) => holds(instance),
                    None => model::Instance::read(project, path).await?.as_ref().and_then(&holds),
                };
                Ok(Attachment { machine: path.name.to_owned(), interface })
            }
            Err(_) => Ok(Attachment { machine: resource_path(user).to_owned(), interface: None }),
        });
        join_all(held).await.into_iter().collect()
    }
}

async fn instances(project: &Project) -> HashMap<String, model::Instance> {
    let keyed = |instance: model::Instance| Some((resource_path(instance.self_link.as_deref()?).to_owned(), instance));
    model::Instance::list(project, None).filter_map(|found| ready(found.ok().and_then(keyed))).collect().await
}

#[async_trait]
impl<N: Native> Natives<Attachable<N>> for Project {
    type Endpoint = &'static str;

    fn rows(&self, endpoint: &'static str, lookup: Option<Lookup<'_>>) -> BoxStream<'_, Result<Attachable<N>, ProviderError>> { Attachable::listed(Natives::<N>::rows(self, endpoint, lookup)) }

    async fn fetch(&self, endpoint: &'static str, id: &str) -> Result<Option<Attachable<N>>, ProviderError> {
        Ok(Natives::<N>::fetch(self, endpoint, id).await?.map(|native| Attachable { native, instances: Arc::new(OnceCell::from(HashMap::new())) }))
    }

    fn id(&self, endpoint: &'static str, owner: Uuid) -> Result<Option<String>, ProviderError> { Natives::<N>::id(self, endpoint, owner) }

    async fn tag<T: Sync>(&self, endpoint: &'static str, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { Natives::<N>::tag(self, endpoint, found, owner).await }

    async fn erase<T: Sync>(&self, endpoint: &'static str, found: &Observation<T>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        Natives::<N>::erase(self, endpoint, found, request).await
    }
}

// --- [DISKS]

#[async_trait]
impl Kind<Project> for Disk {
    type Native = Attachable<model::Disk>;

    const ENDPOINT: &'static str = "resource";

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        check_source(project, request.snapshot).await?;
        let (kind, iops, throughput) = performance(zone_of(project, &project.location)?, request.kind);
        let disk = model::Disk::new()
            .set_size_gb(PROVIDER.gibibytes::<i64>(request.bytes)?)
            .set_or_clear_source_snapshot(request.snapshot.map(|source| format!("projects/{}/global/snapshots/{}", project.id, source.id)))
            .set_or_clear_type(kind)
            .set_or_clear_provisioned_iops(iops)
            .set_or_clear_provisioned_throughput(throughput)
            .set_labels(marks(owner));
        project.insert(Owner::name(<Self as Kind<Project>>::ENDPOINT, owner), disk).await
    }

    async fn apply(project: &Project, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Path { place, name } = model::Disk::at(project, found)?;
        match change {
            Change::Grow(bytes) => {
                let size = PROVIDER.gibibytes::<i64>(*bytes)?;
                if let compute_engine::Location::Region(region) = place {
                    let body = RegionDisksResizeRequest::new().set_size_gb(size);
                    region_disks::ResizeRequest::new().set_region(region).set_disk(name).set_body(body).submit(project).await
                } else {
                    let body = DisksResizeRequest::new().set_size_gb(size);
                    disks::ResizeRequest::new().set_zone(place.name()).set_disk(name).set_body(body).submit(project).await
                }
            }
            Change::Attach(holder) => {
                let body = AttachedDisk::new().set_device_name(holder.interface.unwrap_or(name)).set_source(source(project, &found.location, &found.identity.id)?).set_auto_delete(false);
                let zone = zone_of(project, &holder.machine.location)?;
                instances::AttachDiskRequest::new().set_zone(zone).set_instance(&holder.machine.identity.id).set_body(body).submit(project).await
            }
            Change::Detach(holder) => {
                let held = found.observed.attached.iter().find(|held| held.machine == holder.machine.identity.id);
                let device = held.and_then(|held| held.interface.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, name))?;
                let zone = zone_of(project, &holder.machine.location)?;
                instances::DetachDiskRequest::new().set_zone(zone).set_instance(&holder.machine.identity.id).set_device_name(device).submit(project).await
            }
        }
        .map(Some)
    }

    async fn observe(project: &Project, disk: Attachable<model::Disk>) -> Result<Observation<Self>, ProviderError> {
        let native = &disk.native;
        let link = native.self_link.as_deref().map(resource_path);
        let device = |instance: &model::Instance| instance.disks.iter().find(|held| held.source.as_deref().map(resource_path) == link)?.device_name.clone();
        let attached = disk.attached(project, &native.users, device).await?;
        let count = |value: Option<i64>| value?.try_into().ok().and_then(NonZero::new);
        let kind = last(native.r#type.as_deref()).map(|kind| DiskKind { name: kind, iops: count(native.provisioned_iops), throughput: count(native.provisioned_throughput) });
        let found = native.observation(native.status == Some(disk::Status::Ready), Self { bytes: bytes(native.size_gb), kind, attached })?;
        Ok(Observation {
            location: Location { region: found.location.region.or_else(|| last(native.region.as_deref())), ..found.location },
            failure: (native.status == Some(disk::Status::Failed)).then(|| "creating the Compute Engine disk failed".to_owned()),
            ..found
        })
    }
}

pub(crate) fn placed_id(link: Option<&str>) -> Option<String> {
    let path = resource_path(link?);
    if path.split('/').any(|part| part == "zones") { last(Some(path)) } else { Some(path.to_owned()) }
}

pub(crate) fn performance(zone: &str, kind: Option<&DiskKind>) -> (Option<String>, Option<i64>, Option<i64>) {
    let count = |rate: Option<NonZero<u32>>| rate.map(|rate| rate.get().into());
    (kind.map(|kind| format!("zones/{zone}/diskTypes/{}", kind.name)), count(kind.and_then(|kind| kind.iops)), count(kind.and_then(|kind| kind.throughput)))
}

// --- [SNAPSHOTS]

#[async_trait]
impl Kind<Project> for Snapshot {
    type Native = model::Snapshot;

    const ENDPOINT: &'static str = "resource";

    async fn create(project: &Project, disk: &Observation<Disk>, owner: Uuid) -> Result<Submission, ProviderError> {
        let snapshot = model::Snapshot::new().set_source_disk(source(project, &disk.location, &disk.identity.id)?).set_labels(marks(owner));
        project.insert(Owner::name(<Self as Kind<Project>>::ENDPOINT, owner), snapshot).await
    }

    async fn observe(_: &Project, native: model::Snapshot) -> Result<Observation<Self>, ProviderError> {
        let observed = Self { bytes: bytes(native.disk_size_gb), source: placed_id(native.source_disk.as_deref()), created_at: native.creation_timestamp.as_deref().and_then(|at| at.parse().ok()) };
        Ok(Observation {
            failure: (native.status == Some(snapshot::Status::Failed)).then(|| "taking the Compute Engine snapshot failed".to_owned()),
            ..native.observation(native.status == Some(snapshot::Status::Ready), observed)?
        })
    }
}

pub(crate) fn source(project: &Project, location: &Location, disk: &str) -> Result<String, ProviderError> {
    if disk.contains('/') { Ok(resource_path(disk).to_owned()) } else { Ok(format!("projects/{}/zones/{}/disks/{disk}", project.id, zone_of(project, location)?)) }
}
