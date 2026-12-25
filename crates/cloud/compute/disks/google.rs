use core::future::ready;
use core::num::NonZero;
use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::future::join_all;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use google_cloud_compute_v1::model::{self, AttachedDisk, DisksResizeRequest, RegionDisksResizeRequest, disk, disks, image, instances, region_disks, snapshot};
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{self, Native, Path, last, marks, resource_path, zone_of};
use zirbana_accounts::google::{Mutation, Project};
use zirbana_accounts::{CONCURRENT_READS, Discovery, Kind, Location, Lookup, Observation, Operation, Owner, ProviderError, Refusal, Submission};

use super::{Attachment, Change, Disk, DiskKind, Image, Request, Snapshot, bytes, check_source, check_stopped};
use crate::hardware::architecture;
use crate::machines::Machine;
use crate::machines::google::PROVIDER;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(crate) struct Instances(Arc<OnceCell<HashMap<String, model::Instance>>>);

impl Instances {
    pub(crate) fn unlisted() -> Self { Self(Arc::new(OnceCell::from(HashMap::new()))) }

    pub(crate) fn joined<'scope, N: Native, T: Send + 'scope, Read>(rows: BoxStream<'scope, Result<N, ProviderError>>, observe: impl Fn(N, Self) -> Read + Send + 'scope) -> Discovery<'scope, T>
    where Read: Future<Output = Result<Observation<T>, ProviderError>> + Send + 'scope {
        let instances = Self::default();
        rows.map_ok(move |native| observe(native, instances.clone())).try_buffered(CONCURRENT_READS).boxed()
    }

    pub(crate) async fn attached(&self, project: &Project, users: &[String], holds: impl Fn(&model::Instance) -> Option<String>) -> Result<Vec<Attachment>, ProviderError> {
        let keyed = |instance: model::Instance| Some((resource_path(instance.self_link.as_deref()?).to_owned(), instance));
        let listed = || model::Instance::list(project, None).filter_map(move |found| ready(found.ok().and_then(keyed))).collect();
        let held = users.iter().map(async |user| match model::Instance::path(project, &project.location, user) {
            Ok(path) => {
                let interface = match self.0.get_or_init(listed).await.get(resource_path(user)) {
                    Some(instance) => holds(instance),
                    None => model::Instance::read(project, path).await?.as_ref().and_then(&holds),
                };
                Ok(Attachment { machine: path.name.to_owned(), interface })
            }
            Err(_) => Ok(Attachment { machine: resource_path(user).to_owned(), .. }),
        });
        join_all(held).await.into_iter().collect()
    }
}

// --- [DISKS]

#[async_trait]
impl Kind<Project> for Disk {
    type Native = model::Disk;

    const ENDPOINT: &'static str = "resource";

    fn discover<'scope>(project: &'scope Project, lookup: Option<Lookup<'_>>) -> Discovery<'scope, Self> {
        Instances::joined(<Self as Kind<Project>>::rows(project, lookup), move |native, instances| observed(project, native, instances))
    }

    async fn observe(project: &Project, native: model::Disk) -> Result<Observation<Self>, ProviderError> { observed(project, native, Instances::unlisted()).await }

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
}

async fn observed(project: &Project, native: model::Disk, instances: Instances) -> Result<Observation<Disk>, ProviderError> {
    let link = native.self_link.as_deref().map(resource_path);
    let device = |instance: &model::Instance| instance.disks.iter().find(|held| held.source.as_deref().map(resource_path) == link)?.device_name.clone();
    let attached = instances.attached(project, &native.users, device).await?;
    let count = |value: Option<i64>| value?.try_into().ok().and_then(NonZero::new);
    let kind = last(native.r#type.as_deref()).map(|kind| DiskKind { name: kind, iops: count(native.provisioned_iops), throughput: count(native.provisioned_throughput) });
    let found = native.observation(native.status == Some(disk::Status::Ready), Disk { bytes: bytes(native.size_gb), kind, attached })?;
    Ok(Observation {
        location: Location { region: found.location.region.or_else(|| last(native.region.as_deref())), ..found.location },
        failure: (native.status == Some(disk::Status::Failed)).then(|| "creating the Compute Engine disk failed".to_owned()),
        ..found
    })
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

// --- [IMAGES]

#[async_trait]
impl Kind<Project> for Image {
    type Native = model::Image;

    const ENDPOINT: &'static str = "resource";

    async fn create(project: &Project, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        check_stopped(machine, PROVIDER)?;
        let boot = machine.observed.disks.iter().find(|disk| disk.boot).and_then(|disk| disk.id.as_deref());
        let boot = boot.ok_or_else(|| PROVIDER.refuse(&machine.identity.id, Refusal::Unsupported("an image needs a persistent boot disk")))?;
        let image = model::Image::new().set_source_disk(source(project, &machine.location, boot)?).set_labels(marks(owner));
        project.insert(Owner::name(<Self as Kind<Project>>::ENDPOINT, owner), image).await
    }

    async fn observe(_: &Project, native: model::Image) -> Result<Observation<Self>, ProviderError> {
        let named = native.architecture.as_ref().filter(|arch| **arch != image::Architecture::Unspecified);
        let observed = Self {
            architecture: named.and_then(image::Architecture::name).map(architecture),
            minimum_disk_bytes: bytes(native.disk_size_gb),
            created_at: native.creation_timestamp.as_deref().and_then(|at| at.parse().ok()),
        };
        Ok(Observation {
            failure: (native.status == Some(image::Status::Failed)).then(|| "capturing the Compute Engine image failed".to_owned()),
            ..native.observation(native.status == Some(image::Status::Ready), observed)?
        })
    }
}

fn source(project: &Project, location: &Location, disk: &str) -> Result<String, ProviderError> {
    if disk.contains('/') { Ok(disk.to_owned()) } else { Ok(format!("projects/{}/zones/{}/disks/{disk}", project.id, zone_of(project, location)?)) }
}
